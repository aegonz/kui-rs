use super::*;
use crate::component::data::LifecycleScope;
use crate::component::{
    AnimationModifiers, AnyView, DirtyFlags, Empty, LayoutModifiers, RectView, TextView, VStack,
    VisualModifiers,
};
use crate::environment::Environment;
use crate::layout::LayoutOwner;
use crate::overlay::barrier::install_barrier_lifecycle_probe;
use crate::render::Primitive;
use crate::style::Color;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Default)]
struct LifecycleCounts {
    mounts: Arc<AtomicUsize>,
    unmounts: Arc<AtomicUsize>,
}

impl LifecycleCounts {
    fn view(&self) -> impl View {
        let mounts = Arc::clone(&self.mounts);
        let unmounts = Arc::clone(&self.unmounts);
        LifecycleScope::new(Empty)
            .on_mount(move |_| {
                mounts.fetch_add(1, Ordering::SeqCst);
            })
            .on_unmount(move |_| {
                unmounts.fetch_add(1, Ordering::SeqCst);
            })
    }

    fn animated_view(&self) -> impl View {
        use crate::animation::Curve;
        use std::time::Duration;

        self.view()
            .animated_opacity(
                1.0,
                crate::animation::AnimationSpec::tween(Duration::from_millis(20), Curve::Linear),
            )
            .initial_opacity(0.0)
    }
}

fn empty_element() -> ElementNode {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    AnyView::build_any(&Empty, &mut ctx)
}

fn test_mount_context() -> MountContext {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    let _rx = h.rx;
    MountContext::new(runtime.handle().clone(), h.scheduler)
}

fn mounted_layer() -> (
    tokio::runtime::Runtime,
    crate::test_redraw::TestRedrawHarness,
    MountContext,
    OverlayLayerElement,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let harness = crate::test_redraw::test_redraw_harness();
    let runtime_context = crate::lifecycle::RuntimeContext::new(runtime.handle().clone());
    let mut mount_ctx =
        MountContext::with_runtime_context(runtime_context, Arc::clone(&harness.scheduler))
            .with_dirty_registry(Arc::clone(&harness.registry));
    let mut layer = OverlayLayerElement::new();
    layer.state_storage = Some(Arc::clone(&harness.storage));
    layer.set_window_size(Size::new(640.0, 480.0));
    Lifecycle::on_mount(&mut layer, &mut mount_ctx);
    (runtime, harness, mount_ctx, layer)
}

fn search_popup(query: &str) -> impl View {
    VStack::new((TextView::new(format!("Searching {query}")),))
        .padding(4.0)
        .frame_width(180.0)
        .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
}

fn render_layer(layer: &mut OverlayLayerElement) -> Vec<Primitive> {
    let env = Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let window_size = layer.window_size();

    // The current single-pass layout sizes the layer's barriers; overlay
    // content geometry is written by `layout_overlays`.
    Element::layout(
        layer,
        BoxConstraints::tight(Size::new(window_size.width, window_size.height)),
        &mut layout_ctx,
    );
    layer.layout_overlays(&mut layout_ctx);

    let mut render_ctx = RenderContext::new();
    Element::render(layer, &mut render_ctx, window_size);
    render_ctx.into_primitives()
}

fn primitive_contains_text(primitives: &[Primitive], expected: &str) -> bool {
    primitives.iter().any(|primitive| match primitive {
        Primitive::Text(text) => &text.content[..] == expected,
        Primitive::Group(group) => primitive_contains_text(&group.primitives, expected),
        _ => false,
    })
}

fn red_barrier() -> BarrierElement {
    BarrierElement::new(Some(Color::rgba(0xFF, 0x00, 0x00, 0xFF)), true)
}

fn red_barrier_node() -> crate::component::ElementNode {
    crate::component::ElementNode::new(red_barrier())
}

fn modal_options() -> OverlayShowOptions {
    OverlayShowOptions::new(
        BarrierBehavior::Modal {
            backdrop: Some(Color::rgba(0x00, 0x00, 0x00, 0x99)),
        },
        FocusScopeBehavior::Isolated,
    )
}

fn modal_options_without_outside_dismiss() -> OverlayShowOptions {
    modal_options().with_dismiss_on_outside_press(false)
}

fn no_barrier_options() -> OverlayShowOptions {
    OverlayShowOptions::new(BarrierBehavior::None, FocusScopeBehavior::Inherit)
}

fn popup_options() -> OverlayShowOptions {
    OverlayShowOptions::new(
        BarrierBehavior::DismissOnOutsidePress,
        FocusScopeBehavior::Inherit,
    )
}

#[test]
fn overlay_layer_is_sized_by_parent_and_computes_window_size() {
    let layer = OverlayLayerElement::new();
    let bounded = BoxConstraints::loose(Size::new(640.0, 480.0));
    assert!(Element::sized_by_parent(&layer));
    assert_eq!(
        Element::compute_size(&layer, bounded),
        Size::new(640.0, 480.0),
    );
    assert_eq!(
        Element::compute_size(&layer, BoxConstraints::unbounded()),
        Size::ZERO,
    );
}

#[test]
fn top_level_content_type_swap_marks_retained_boundary_layout_changed() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let id = layer.show_with_options(
        OverlayKind::Modal,
        &Empty,
        &mut build_ctx,
        &mut mount_ctx,
        no_barrier_options(),
    );
    let retained_boundary_id = layer
        .element_for(id)
        .expect("layer owns retained overlay boundary")
        .element_id();
    let _ = harness.registry.drain_layout_changed();

    let _ = layer.update_overlay(
        id,
        OverlayKind::Modal,
        &RectView::new(),
        &mut build_ctx,
        &mut mount_ctx,
        no_barrier_options(),
    );

    assert!(
        harness.registry.is_layout_changed(retained_boundary_id),
        "replacing the boundary child must attribute layout change to the retained root",
    );
}

#[derive(Clone)]
struct OverlayMetricsProbeView {
    seen: Arc<Mutex<Vec<Size>>>,
}

struct OverlayMetricsProbeElement {
    id: ElementId,
    seen: Arc<Mutex<Vec<Size>>>,
}

impl View for OverlayMetricsProbeView {
    type Element = OverlayMetricsProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        OverlayMetricsProbeElement {
            id: ElementId::new(),
            seen: Arc::clone(&self.seen),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for OverlayMetricsProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let metrics = ctx
            .get::<crate::responsive::ContainerMetrics>()
            .expect("root and anchored overlay environments install container metrics");
        self.seen.lock().unwrap().push(metrics.size);
        constraints.constrain(Size::new(50.0, 20.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn assert_equal_constraint_scope_transition(
    first_kind: OverlayKind,
    second_kind: OverlayKind,
    expected_metrics: [Size; 2],
) {
    let window_size = Size::new(640.0, 480.0);
    let mut env = Environment::new();
    crate::responsive::install_root_metrics(&mut env, window_size, 1.0);
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let view = OverlayMetricsProbeView {
        seen: Arc::clone(&seen),
    };
    let mut layer = OverlayLayerElement::new();
    layer.set_window_size(window_size);
    let id = layer.show_with_options(
        first_kind,
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        no_barrier_options(),
    );

    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    layer.layout_overlays(&mut layout_ctx);
    let _ =
        layer.update_overlay_presentation(id, second_kind, &mut mount_ctx, no_barrier_options());
    layer.layout_overlays(&mut layout_ctx);

    assert_eq!(
        seen.lock().unwrap().as_slice(),
        expected_metrics,
        "equal outer constraints must not hide a change in overlay environment scope",
    );
}

#[test]
fn modal_to_popup_equal_constraints_invalidates_scoped_environment() {
    let anchor = Rect::from_xywh(20.0, 30.0, 120.0, 40.0);
    let popup = OverlayKind::Popup {
        anchor,
        placement: Placement::BottomStart,
        width: crate::overlay::PopupWidth::Window,
        callout: None,
    };
    assert_equal_constraint_scope_transition(
        OverlayKind::Modal,
        popup,
        [Size::new(640.0, 480.0), anchor.size],
    );
}

#[test]
fn popup_to_modal_equal_constraints_invalidates_scoped_environment() {
    let anchor = Rect::from_xywh(20.0, 30.0, 120.0, 40.0);
    let popup = OverlayKind::Popup {
        anchor,
        placement: Placement::BottomStart,
        width: crate::overlay::PopupWidth::Window,
        callout: None,
    };
    assert_equal_constraint_scope_transition(
        popup,
        OverlayKind::Modal,
        [anchor.size, Size::new(640.0, 480.0)],
    );
}

#[test]
fn layer_runtime_has_no_geometry_derived_show_entry_point() {
    let source = include_str!("../layer.rs");
    assert!(
        !source.contains("pub fn show("),
        "OverlayLayerElement must require explicit OverlayShowOptions"
    );
    assert!(
        !source.contains("fn conventional_options_for_kind("),
        "runtime behavior must not be derived from OverlayKind geometry"
    );
    for removed in [
        "mark_all_dirty",
        "dismiss_all_of_kind",
        "compute_dismiss_at",
        "pub shown_at:",
        "pub dismiss_at:",
        "pub fn update(",
    ] {
        assert!(
            !source.contains(removed),
            "removed overlay-layer surface must stay deleted: {removed}"
        );
    }
}

#[test]
fn update_overlay_reconciles_clean_content_with_new_view_props() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);
    let kind = OverlayKind::popup(anchor, Placement::BottomStart);

    let initial = search_popup("s");
    let id = layer.show_with_options(
        kind.clone(),
        &initial,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );
    let primitives = render_layer(&mut layer);
    assert!(primitive_contains_text(&primitives, "Searching s"));

    let updated = search_popup("spy");
    let _ = layer.update_overlay(
        id,
        kind,
        &updated,
        &mut build_ctx,
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );

    let primitives = render_layer(&mut layer);
    assert!(
        primitive_contains_text(&primitives, "Searching spy"),
        "overlay update must not dirty-skip a fresh popup view"
    );
    assert!(!primitive_contains_text(&primitives, "Searching s"));
}

#[test]
fn add_overlay_without_barrier_assigns_sequential_indices() {
    let mut layer = OverlayLayerElement::new();
    let first = OverlayId::new(1);
    let second = OverlayId::new(2);

    let first_index = layer.add_overlay_child(first, empty_element(), None);
    let second_index = layer.add_overlay_child(second, empty_element(), None);

    assert_eq!(first_index, 0);
    assert_eq!(second_index, 1);
    assert_eq!(layer.content_idx_for(first), Some(0));
    assert_eq!(layer.content_idx_for(second), Some(1));
}

#[test]
fn add_overlay_with_barrier_inserts_barrier_before_content() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    let content_idx = layer.add_overlay_child(id, empty_element(), Some(red_barrier_node()));
    assert_eq!(content_idx, 1);
    assert_eq!(layer.content_idx_for(id), Some(1));
}

#[test]
fn remove_overlay_detaches_both_barrier_and_content() {
    let mut layer = OverlayLayerElement::new();
    let id_a = OverlayId::new(1);
    let id_b = OverlayId::new(2);
    layer.add_overlay_child(id_a, empty_element(), Some(red_barrier_node()));
    let b_content_idx = layer.add_overlay_child(id_b, empty_element(), None);
    assert_eq!(b_content_idx, 2);

    let removed = layer.remove_overlay(id_a);
    assert!(removed.is_some());
    assert_eq!(layer.content_idx_for(id_a), None);
    assert_eq!(layer.content_idx_for(id_b), Some(0));
}

#[test]
fn remove_middle_overlay_repacks_indices_for_following_entries() {
    let mut layer = OverlayLayerElement::new();
    let id_a = OverlayId::new(1);
    let id_b = OverlayId::new(2);
    let id_c = OverlayId::new(3);
    layer.add_overlay_child(id_a, empty_element(), None);
    layer.add_overlay_child(id_b, empty_element(), None);
    layer.add_overlay_child(id_c, empty_element(), None);

    assert!(layer.remove_overlay(id_b).is_some());
    assert_eq!(layer.content_idx_for(id_a), Some(0));
    assert_eq!(layer.content_idx_for(id_b), None);
    assert_eq!(layer.content_idx_for(id_c), Some(1));
}

#[test]
fn sync_barrier_installs_barrier_before_existing_content() {
    let mut layer = OverlayLayerElement::new();
    let mut mount_ctx = test_mount_context();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), None);
    assert_eq!(layer.content_idx_for(id), Some(0));

    layer.sync_barrier(id, Some(red_barrier()), &mut mount_ctx);
    assert_eq!(layer.content_idx_for(id), Some(1));
}

#[test]
fn sync_barrier_none_removes_existing_barrier_and_repacks_content() {
    let mut layer = OverlayLayerElement::new();
    let mut mount_ctx = test_mount_context();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), Some(red_barrier_node()));
    assert_eq!(layer.content_idx_for(id), Some(1));

    layer.sync_barrier(id, None, &mut mount_ctx);
    assert_eq!(layer.content_idx_for(id), Some(0));
}

#[test]
fn full_update_reuses_live_barrier_and_unmounts_it_on_kind_flip() {
    let (_runtime, harness, mut mount_ctx, mut layer) = mounted_layer();
    let barrier_mounts = Arc::new(AtomicUsize::new(0));
    let barrier_unmounts = Arc::new(AtomicUsize::new(0));
    let _probe =
        install_barrier_lifecycle_probe(Arc::clone(&barrier_mounts), Arc::clone(&barrier_unmounts));
    let content = LifecycleCounts::default();
    let env = Environment::new();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(mount_ctx.runtime_context().clone()));
    let id = layer.show_with_options(
        OverlayKind::Modal,
        &content.view(),
        &mut build_ctx,
        &mut mount_ctx,
        modal_options(),
    );

    assert_eq!(content.mounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_mounts.load(Ordering::SeqCst), 1);

    // A config-only full update mutates the existing barrier. It must not
    // mount a throwaway controller/subscription node.
    let _ = layer.update_overlay(
        id,
        OverlayKind::Modal,
        &content.view(),
        &mut build_ctx,
        &mut mount_ctx,
        modal_options_without_outside_dismiss().with_dismiss_on_escape(false),
    );
    assert_eq!(barrier_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 0);

    // A simultaneous presentation + barrier-policy flip removes and
    // deep-unmounts the mounted barrier while preserving content.
    let _ = layer.update_overlay(
        id,
        OverlayKind::popup(Rect::ZERO, Placement::BottomStart),
        &content.view(),
        &mut build_ctx,
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(content.unmounts.load(Ordering::SeqCst), 0);
}

#[test]
fn presentation_kind_flips_mount_and_unmount_exactly_one_barrier() {
    let (_runtime, harness, mut mount_ctx, mut layer) = mounted_layer();
    let barrier_mounts = Arc::new(AtomicUsize::new(0));
    let barrier_unmounts = Arc::new(AtomicUsize::new(0));
    let _probe =
        install_barrier_lifecycle_probe(Arc::clone(&barrier_mounts), Arc::clone(&barrier_unmounts));
    let content = LifecycleCounts::default();
    let env = Environment::new();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(mount_ctx.runtime_context().clone()));
    let popup = OverlayKind::popup(Rect::ZERO, Placement::BottomStart);
    let id = layer.show_with_options(
        popup.clone(),
        &content.view(),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    let _ =
        layer.update_overlay_presentation(id, OverlayKind::Modal, &mut mount_ctx, modal_options());
    assert_eq!(barrier_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 0);

    // Config-only presentation updates preserve barrier identity/lifecycle.
    let _ = layer.update_overlay_presentation(
        id,
        OverlayKind::Modal,
        &mut mount_ctx,
        modal_options_without_outside_dismiss(),
    );
    assert_eq!(barrier_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 0);

    let _ =
        layer.update_overlay_presentation(id, popup, &mut mount_ctx, OverlayShowOptions::default());
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(content.unmounts.load(Ordering::SeqCst), 0);
}

#[test]
fn immediate_dismiss_batches_barrier_and_content_lifecycle_teardown() {
    let (_runtime, harness, mut mount_ctx, mut layer) = mounted_layer();
    let barrier_mounts = Arc::new(AtomicUsize::new(0));
    let barrier_unmounts = Arc::new(AtomicUsize::new(0));
    let _probe =
        install_barrier_lifecycle_probe(Arc::clone(&barrier_mounts), Arc::clone(&barrier_unmounts));
    let content = LifecycleCounts::default();
    let env = Environment::new();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(mount_ctx.runtime_context().clone()));
    let now = Instant::now();
    let id = layer.show_with_options(
        OverlayKind::Modal,
        &content.view(),
        &mut build_ctx,
        &mut mount_ctx,
        modal_options(),
    );
    let lifecycle_ctx = LifecycleContext::new(now, mount_ctx.runtime_context().clone())
        .with_state_storage(Some(Arc::clone(&harness.storage)));

    assert!(layer.dismiss(id, &lifecycle_ctx));
    assert!(layer.get(id).is_none());
    assert_eq!(content.mounts.load(Ordering::SeqCst), 1);
    assert_eq!(content.unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 1);
}

#[test]
fn animated_completion_dismiss_unmounts_barrier_and_content_once() {
    use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::SchedulerBinding;
    use std::time::Duration;

    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let scheduler = SchedulerBinding::new(clock, tx);
    let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let harness = crate::test_redraw::test_redraw_harness();
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), Arc::clone(&scheduler))
        .with_dirty_registry(registry);
    let mut layer = OverlayLayerElement::new();
    layer.state_storage = Some(Arc::clone(&harness.storage));
    layer.set_window_size(Size::new(640.0, 480.0));
    Lifecycle::on_mount(&mut layer, &mut mount_ctx);

    let barrier_mounts = Arc::new(AtomicUsize::new(0));
    let barrier_unmounts = Arc::new(AtomicUsize::new(0));
    let _probe =
        install_barrier_lifecycle_probe(Arc::clone(&barrier_mounts), Arc::clone(&barrier_unmounts));
    let content = LifecycleCounts::default();
    let env = Environment::new();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(mount_ctx.runtime_context().clone()));
    let id = layer.show_with_options(
        OverlayKind::Modal,
        &content.animated_view(),
        &mut build_ctx,
        &mut mount_ctx,
        modal_options(),
    );
    let start_ctx = LifecycleContext::new(t0, mount_ctx.runtime_context().clone())
        .with_state_storage(Some(Arc::clone(&harness.storage)));
    let transition = Transaction::default()
        .with_animation(Some(AnimationSpec::linear(Duration::from_millis(20))));
    assert!(layer.dismiss_with_transaction(id, transition, &start_ctx));
    assert!(layer.get(id).is_some_and(|entry| entry.exiting));

    scheduler.handle_begin_frame(t0);
    scheduler.handle_post_frame_callbacks();
    let done = t0 + Duration::from_millis(40);
    scheduler.handle_begin_frame(done);
    scheduler.handle_post_frame_callbacks();
    let done_ctx = LifecycleContext::new(done, mount_ctx.runtime_context().clone())
        .with_state_storage(Some(Arc::clone(&harness.storage)));
    assert!(layer.prune_completed_removals(&done_ctx));
    assert!(layer.get(id).is_none());
    assert_eq!(content.unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(barrier_unmounts.load(Ordering::SeqCst), 1);
}

#[test]
fn replace_element_returns_old_subtree_and_keeps_index() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), None);

    let old = layer.replace_element(id, empty_element());
    assert!(old.is_some());
    assert_eq!(layer.content_idx_for(id), Some(0));
}

#[test]
fn set_overlay_bounds_updates_cached_child_bounds() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), None);
    let bounds = Rect::from_xywh(10.0, 20.0, 30.0, 40.0);
    layer.set_overlay_bounds(id, bounds);
    assert_eq!(Element::cached_child_bounds(&layer)[0], bounds);
}

#[test]
fn element_for_mut_returns_none_after_removal() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), None);
    assert!(layer.element_for_mut(id).is_some());
    layer.remove_overlay(id);
    assert!(layer.element_for_mut(id).is_none());
}

fn install_blocking(layer: &mut OverlayLayerElement, id: OverlayId) {
    layer.add_overlay_child(id, empty_element(), Some(red_barrier_node()));
    // Mirror the typed production policy: modal geometry and pointer blocking
    // are independent axes, and this fixture needs both.
    let entry = layer.get_mut(id).expect("entry");
    entry.kind = OverlayKind::modal();
    entry.barrier = BarrierBehavior::Modal {
        backdrop: Some(Color::RED),
    };
    entry.dismiss_on_escape = true;
}

fn install_popup(layer: &mut OverlayLayerElement, id: OverlayId) {
    install_popup_at(
        layer,
        id,
        Rect::from_xywh(10.0, 10.0, 100.0, 30.0),
        Rect::from_xywh(10.0, 44.0, 160.0, 90.0),
    );
}

fn install_popup_at(layer: &mut OverlayLayerElement, id: OverlayId, anchor: Rect, bounds: Rect) {
    // Mirror the production `show_with_options` path, which wraps ALL overlay
    // content in a `ScrollBoundaryElement`. Tests that drive `update_overlay`
    // (which reconciles *through* the boundary) rely on the stored element
    // being that wrapper.
    layer.add_overlay_child(id, wrap_for_scroll_occlusion(empty_element()), None);
    layer.set_bounds(id, bounds);
    let entry = layer.get_mut(id).expect("entry");
    entry.kind = OverlayKind::popup(anchor, Placement::BottomStart);
    entry.dismiss_on_outside_press = true;
    entry.dismiss_on_escape = true;
}

#[test]
fn topmost_escape_targets_the_topmost_active_entry() {
    let mut layer = OverlayLayerElement::new();
    let bottom = OverlayId::new(1);
    let top = OverlayId::new(2);
    install_blocking(&mut layer, bottom);
    install_blocking(&mut layer, top);

    assert_eq!(layer.request_dismiss_topmost_escape(), Some(top));
}

#[test]
fn topmost_escape_skips_entries_already_exiting() {
    let mut layer = OverlayLayerElement::new();
    let bottom = OverlayId::new(1);
    let top = OverlayId::new(2);
    install_blocking(&mut layer, bottom);
    install_blocking(&mut layer, top);

    layer.get_mut(top).expect("entry").exiting = true;

    // The top entry is mid-dismiss; Esc should target the next live
    // blocking modal below it rather than re-firing on the dying one.
    assert_eq!(layer.request_dismiss_topmost_escape(), Some(bottom));
}

#[test]
fn topmost_escape_returns_none_with_no_overlays() {
    let mut layer = OverlayLayerElement::new();
    assert!(layer.request_dismiss_topmost_escape().is_none());
}

#[test]
fn non_blocking_popup_outside_click_requests_dismiss() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    install_popup(&mut layer, id);

    assert_eq!(
        layer.request_dismiss_non_blocking_chain_at(Point::new(300.0, 300.0)),
        vec![id]
    );
    assert_eq!(layer.take_dismiss_batches(), vec![vec![id]]);
}

#[test]
fn non_blocking_popup_inside_content_or_anchor_does_not_request_dismiss() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    install_popup(&mut layer, id);

    assert!(
        layer
            .request_dismiss_non_blocking_chain_at(Point::new(20.0, 60.0))
            .is_empty()
    );
    assert!(
        layer
            .request_dismiss_non_blocking_chain_at(Point::new(20.0, 20.0))
            .is_empty()
    );
    assert!(layer.take_dismiss_batches().is_empty());
}

// J6: an outside press must close the WHOLE light-dismiss chain in one
// click (platform convention), not peel one overlay per click.
#[test]
fn outside_click_dismisses_the_full_light_dismiss_chain() {
    let mut layer = OverlayLayerElement::new();
    let menu = OverlayId::new(1);
    let submenu = OverlayId::new(2);
    // Parent menu: content at (10,44)-(170,134).
    install_popup_at(
        &mut layer,
        menu,
        Rect::from_xywh(10.0, 10.0, 100.0, 30.0),
        Rect::from_xywh(10.0, 44.0, 160.0, 90.0),
    );
    // Submenu anchored to a menu item INSIDE the parent's content.
    install_popup_at(
        &mut layer,
        submenu,
        Rect::from_xywh(20.0, 60.0, 140.0, 20.0),
        Rect::from_xywh(180.0, 60.0, 160.0, 90.0),
    );

    // Press lands outside both content rects and both anchors.
    let dismissed = layer.request_dismiss_non_blocking_chain_at(Point::new(400.0, 300.0));
    assert_eq!(
        dismissed,
        vec![submenu, menu],
        "one outside press must dismiss the entire chain, topmost first"
    );
    assert_eq!(layer.take_dismiss_batches(), vec![vec![submenu, menu]]);
}

// J6: a press inside a nested child keeps the anchoring parent open —
// dismissing the parent would orphan the live child.
#[test]
fn click_inside_nested_child_keeps_the_anchoring_parent() {
    let mut layer = OverlayLayerElement::new();
    let menu = OverlayId::new(1);
    let submenu = OverlayId::new(2);
    install_popup_at(
        &mut layer,
        menu,
        Rect::from_xywh(10.0, 10.0, 100.0, 30.0),
        Rect::from_xywh(10.0, 44.0, 160.0, 90.0),
    );
    // Submenu's anchor is inside the parent menu's content bounds.
    install_popup_at(
        &mut layer,
        submenu,
        Rect::from_xywh(20.0, 60.0, 140.0, 20.0),
        Rect::from_xywh(180.0, 60.0, 160.0, 90.0),
    );

    // Press inside the submenu's content.
    assert!(
        layer
            .request_dismiss_non_blocking_chain_at(Point::new(200.0, 100.0))
            .is_empty(),
        "press inside the nested child must keep the whole anchored chain"
    );
    assert!(layer.take_dismiss_batches().is_empty());
}

// J6: a press inside an upper popover that does NOT anchor into a lower
// one dismisses only the lower, unrelated popover.
#[test]
fn click_inside_unrelated_upper_popover_dismisses_only_the_lower() {
    let mut layer = OverlayLayerElement::new();
    let lower = OverlayId::new(1);
    let upper = OverlayId::new(2);
    install_popup_at(
        &mut layer,
        lower,
        Rect::from_xywh(10.0, 10.0, 100.0, 30.0),
        Rect::from_xywh(10.0, 44.0, 160.0, 90.0),
    );
    // Upper popover anchored elsewhere — its anchor is NOT inside the
    // lower popover's content, so the two are unrelated.
    install_popup_at(
        &mut layer,
        upper,
        Rect::from_xywh(400.0, 10.0, 100.0, 30.0),
        Rect::from_xywh(400.0, 44.0, 160.0, 90.0),
    );

    // Press inside the upper popover's content: the upper survives, the
    // unrelated lower popover light-dismisses.
    assert_eq!(
        layer.request_dismiss_non_blocking_chain_at(Point::new(420.0, 60.0)),
        vec![lower]
    );
    assert_eq!(layer.take_dismiss_batches(), vec![vec![lower]]);
}

// J6: a press inside the parent menu (off the submenu's anchor item)
// closes the submenu but keeps the parent.
#[test]
fn click_inside_parent_menu_dismisses_the_submenu_only() {
    let mut layer = OverlayLayerElement::new();
    let menu = OverlayId::new(1);
    let submenu = OverlayId::new(2);
    install_popup_at(
        &mut layer,
        menu,
        Rect::from_xywh(10.0, 10.0, 100.0, 30.0),
        Rect::from_xywh(10.0, 44.0, 160.0, 90.0),
    );
    install_popup_at(
        &mut layer,
        submenu,
        Rect::from_xywh(20.0, 60.0, 140.0, 20.0),
        Rect::from_xywh(180.0, 60.0, 160.0, 90.0),
    );

    // Press inside the parent's content but outside the submenu's
    // content AND outside the submenu's anchor item.
    assert_eq!(
        layer.request_dismiss_non_blocking_chain_at(Point::new(30.0, 120.0)),
        vec![submenu]
    );
    assert_eq!(layer.take_dismiss_batches(), vec![vec![submenu]]);
}

#[test]
fn update_overlay_preserves_measured_bounds_for_idempotent_re_emit() {
    // Regression: declarative popup requests are re-emitted every
    // frame from `collect_overlay_requests`. Each frame's
    // `update_overlay` must leave bounds untouched — only
    // `layout_overlays` is allowed to write geometry. If
    // `update_overlay` ever wrote bounds again, pointer dispatch
    // could see a stale rect for one frame and mis-dismiss the
    // popup whenever the click lands outside that sub-area.
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    install_popup(&mut layer, id);
    // `install_popup` calls `set_bounds` to simulate a completed
    // layout pass. After this, `entry.bounds` is `Some(measured)`.
    let measured = layer.get(id).expect("entry").bounds.expect("laid out");
    assert_eq!(measured.size.width, 160.0);
    assert_eq!(measured.size.height, 90.0);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let env = Environment::new();
    let h = crate::test_redraw::test_redraw_harness();
    let _rx = h.rx;
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), h.scheduler);
    let same_kind = layer.get(id).expect("entry").kind.clone();
    let _ = layer.update_overlay(
        id,
        same_kind,
        &Empty,
        &mut build_ctx,
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );
    let after_update = layer.get(id).expect("entry").bounds;
    assert_eq!(
        after_update,
        Some(measured),
        "update_overlay must not touch entry.bounds — layout_overlays \
         is the sole writer."
    );
}

#[test]
fn entry_bounds_is_none_until_layout_runs() {
    // Brand-new entries have no measured geometry. The
    // `bounds: Option<Rect>` field encodes "not yet laid out" in
    // the type system so consumers cannot accidentally route
    // against placeholder rects.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);
    let kind = OverlayKind::popup(anchor, Placement::BottomStart);

    let id = layer.show_with_options(
        kind,
        &search_popup("s"),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    assert_eq!(
        layer.get(id).expect("entry").bounds,
        None,
        "fresh entries must start with bounds = None until layout writes them"
    );
}

#[test]
fn pre_layout_outside_click_does_not_dismiss() {
    // Regression: an outside-click that arrives before
    // `layout_overlays` has measured the popup must not enqueue a
    // dismiss — there is no "outside" yet because the box is
    // unknown. Treating `bounds: None` as "not hittable" makes
    // pointer dispatch wait one frame for layout instead of
    // racing it.
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    let anchor = Rect::from_xywh(10.0, 10.0, 100.0, 30.0);
    layer.add_overlay_child(id, empty_element(), None);
    let entry = layer.get_mut(id).expect("entry");
    entry.kind = OverlayKind::popup(anchor, Placement::BottomStart);
    entry.dismiss_on_outside_press = true;
    entry.dismiss_on_escape = true;
    // Crucially: do NOT call `set_bounds` — leave bounds = None.

    assert!(
        layer
            .request_dismiss_non_blocking_chain_at(Point::new(300.0, 300.0))
            .is_empty(),
        "pre-layout entries must not be dismissed by outside-clicks; \
         their hit region is unknown until layout_overlays runs."
    );
    assert!(layer.take_dismiss_batches().is_empty());
}

#[test]
fn popup_escape_requests_topmost_dismiss() {
    let mut layer = OverlayLayerElement::new();
    let bottom = OverlayId::new(1);
    let top = OverlayId::new(2);
    install_popup(&mut layer, bottom);
    install_popup(&mut layer, top);

    assert_eq!(layer.request_dismiss_topmost_escape(), Some(top));
    assert_eq!(layer.take_dismiss_batches(), vec![vec![top]]);
}

#[test]
fn barrier_idx_for_content_child_finds_sibling_barrier() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), Some(red_barrier_node()));
    // children = [barrier(0), content(1)]
    assert_eq!(layer.barrier_idx_for_content_child(1), Some(0));
    // Asking about a non-content index returns None.
    assert_eq!(layer.barrier_idx_for_content_child(0), None);
}

#[test]
fn barrier_idx_for_content_child_returns_none_when_no_barrier_installed() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), None);
    assert_eq!(layer.barrier_idx_for_content_child(0), None);
}

#[test]
fn request_dismiss_topmost_escape_flips_blocking_barrier_flag_and_returns_id() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    install_blocking(&mut layer, id);
    assert!(!layer.has_dismiss_request());

    let dismissed = layer.request_dismiss_topmost_escape();
    assert_eq!(dismissed, Some(id));
    assert!(layer.has_dismiss_request());
}

#[test]
fn request_dismiss_topmost_escape_no_ops_when_no_overlay_active() {
    let mut layer = OverlayLayerElement::new();
    assert!(layer.request_dismiss_topmost_escape().is_none());
}

#[test]
fn request_dismiss_topmost_escape_stops_when_top_entry_opts_out() {
    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(
        id,
        empty_element(),
        Some(ElementNode::new(BarrierElement::with_dismiss_on_escape(
            Some(Color::rgba(0xFF, 0x00, 0x00, 0xFF)),
            true,
            false, // dismiss_on_escape opted out
        ))),
    );
    layer.get_mut(id).expect("entry").kind = OverlayKind::modal();

    assert!(layer.request_dismiss_topmost_escape().is_none());
    assert!(!layer.has_dismiss_request());
}

/// A popup whose content explicitly fills its proposed width — useful
/// for asserting the proposal contract: `entry.bounds.width` after
/// `layout_overlays` is exactly the `at_most` value the layer
/// proposed.
fn fill_width_popup() -> impl View {
    use crate::component::LayoutModifiers;
    crate::component::primitives::RectView::new()
        .fill(Color::rgb(0x11, 0x11, 0x1b))
        .fill_width()
        .frame_height(40.0)
}

fn measured_width(layer: &mut OverlayLayerElement, id: OverlayId) -> f32 {
    let env = Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    layer.layout_overlays(&mut layout_ctx);
    layer
        .get(id)
        .expect("entry")
        .bounds
        .expect("layout_overlays writes bounds")
        .size
        .width
}

#[test]
fn popup_width_window_is_the_default_and_resolves_to_window_width() {
    // The window-bounded default lets `.fill_width()` inside the popup
    // expand to the full available window width.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);
    let id = layer.show_with_options(
        OverlayKind::popup(anchor, Placement::BottomStart),
        &fill_width_popup(),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    assert!(
        (measured_width(&mut layer, id) - window_size.width).abs() < 0.5,
        "Default popup proposal must be at_most(window_width)",
    );
}

#[test]
fn popup_width_anchor_width_resolves_to_anchor_width() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(50.0, 80.0, 220.0, 30.0);
    let id = layer.show_with_options(
        OverlayKind::popup_with_width(
            anchor,
            Placement::BottomStart,
            crate::overlay::PopupWidth::AnchorWidth,
        ),
        &fill_width_popup(),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // The fill-width content should pick up the anchor's width as its
    // resolved size — exactly the dropdown-matching-trigger pattern.
    assert!(
        (measured_width(&mut layer, id) - 220.0).abs() < 0.5,
        "AnchorWidth must propose at_most(anchor.width); got {}",
        measured_width(&mut layer, id),
    );
}

#[test]
fn popup_width_fixed_resolves_to_the_explicit_value() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(50.0, 80.0, 30.0, 30.0);
    let id = layer.show_with_options(
        OverlayKind::popup_with_width(
            anchor,
            Placement::BottomStart,
            crate::overlay::PopupWidth::Fixed(180.0),
        ),
        &fill_width_popup(),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    assert!(
        (measured_width(&mut layer, id) - 180.0).abs() < 0.5,
        "Fixed(180) must propose at_most(180); got {}",
        measured_width(&mut layer, id),
    );
}

// ---------------------------------------------------------------------------
// REGRESSION: dismiss-transition through the scroll-boundary wrapper.
//
// `dismiss_with_transaction` calls `begin_removal_transition` on the layer's
// STORED element for the overlay. For non-blocking popups that stored element
// is a `ScrollBoundaryElement` (commit 8e7ef364). `begin_removal_transition`
// and `removal_transition_complete` are dispatched DIRECTLY to the stored
// element and are NOT auto-recursed by the `AnyElement` blanket impl — they
// rely on each element forwarding to its child. The boundary therefore
// implements `Lifecycle` to forward those hooks to its child; a non-blocking
// popup whose content has an exit transition is retained (exiting) while the
// fade-out plays. Blocking and non-blocking overlays now share the same
// scroll-boundary wrapper; the modal control additionally proves that a live
// barrier does not interfere with forwarding the content transition.
// ---------------------------------------------------------------------------

/// Build a `LifecycleContext` + `MountContext` pair backed by a runtime that
/// outlives the whole test (the helper `test_mount_context` drops its runtime
/// on return, which is fine for mount-only tests but not for an unmount path
/// that needs a live handle).
fn animated_opacity_popup() -> impl View {
    use crate::animation::Curve;
    use crate::component::AnimationModifiers;
    use std::time::Duration;
    // A fade-in wrapper: target 1.0, initial 0.0. On exit it animates back
    // toward 0.0, so `begin_removal_transition` returns `true` and the
    // element must be retained until the fade completes.
    search_popup("s")
        .animated_opacity(
            1.0,
            crate::animation::AnimationSpec::tween(Duration::from_millis(200), Curve::Linear),
        )
        .initial_opacity(0.0)
}

#[test]
fn popup_exit_transition_is_retained_through_scroll_boundary() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    let _rx = h.rx;
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), h.scheduler);

    let env = Environment::new();
    let h2 = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = h2.build_context(&env);

    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    // Mount the layer so its `runtime` is captured (needed by the
    // immediate-unmount path inside `dismiss_with_transaction`).
    Lifecycle::on_mount(&mut layer, &mut mount_ctx);

    let now = Instant::now();
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);

    // NON-BLOCKING popup → content wrapped in a ScrollBoundaryElement.
    let popup_id = layer.show_with_options(
        OverlayKind::popup(anchor, Placement::BottomStart),
        &animated_opacity_popup(),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );
    // A measure pass so the content's opacity field is wired up.
    let _ = render_layer(&mut layer);

    let lifecycle_ctx =
        crate::lifecycle::LifecycleContext::new(now, mount_ctx.runtime_context().clone());

    // Dismiss with an exit transition. The popup content's
    // `AnimatedOpacityElement::begin_removal_transition` would return `true`
    // and the entry SHOULD be retained (exiting) while the fade plays.
    let removed = layer.dismiss_with_transaction(
        popup_id,
        crate::animation::Transaction::default(),
        &lifecycle_ctx,
    );
    assert!(removed, "dismiss must find the overlay");

    // The `ScrollBoundaryElement` wrapper forwards `begin_removal_transition`
    // to its child (the content's `AnimatedOpacityElement`), which returns
    // `true`, so the popup is RETAINED and marked exiting while its fade-out
    // plays — exactly the same positive behavior the modal control
    // below asserts. Before the fix the boundary swallowed the transition
    // (no `Lifecycle` impl) and the popup was unmounted immediately.
    assert!(
        layer.get(popup_id).is_some_and(|e| e.exiting),
        "a non-blocking popup with an exit transition must be retained \
         (exiting) through the scroll-boundary wrapper, not unmounted \
         immediately"
    );
}

#[test]
fn dismiss_transition_is_retained_for_modal_with_barrier_control() {
    // Control: a blocking modal uses the same boundary-wrapped content plus a
    // barrier. Its exit transition must remain reachable and retained.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    let _rx = h.rx;
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), h.scheduler);

    let env = Environment::new();
    let h2 = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = h2.build_context(&env);

    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    Lifecycle::on_mount(&mut layer, &mut mount_ctx);

    let now = Instant::now();

    // BLOCKING modal → boundary-wrapped content plus a barrier.
    let modal_id = layer.show_with_options(
        OverlayKind::Modal,
        &animated_opacity_popup(),
        &mut build_ctx,
        &mut mount_ctx,
        modal_options(),
    );
    let _ = render_layer(&mut layer);

    let lifecycle_ctx =
        crate::lifecycle::LifecycleContext::new(now, mount_ctx.runtime_context().clone());

    let removed = layer.dismiss_with_transaction(
        modal_id,
        crate::animation::Transaction::default(),
        &lifecycle_ctx,
    );
    assert!(removed, "dismiss must find the overlay");

    assert!(
        layer.get(modal_id).is_some_and(|e| e.exiting),
        "a barrier-backed modal with an exit transition is retained (exiting) — \
         control case for the popup path"
    );
}

// ---------------------------------------------------------------------------
// REGRESSION: a popup<->modal kind flip with UNCHANGED content type must
// reconcile the content IN PLACE (preserving element state — scroll offset,
// field text, in-flight animations) instead of rebuilding it fresh.
//
// Mechanism: all overlay content is wrapped in a `ScrollBoundaryElement`, so
// the wrap never changes on a kind flip; the flip is therefore an in-place
// reconcile-through-the-boundary (state preserved) followed by a barrier
// add/remove. Before the uniform-wrap fix the flip toggled the wrap, forcing
// a `build_mounted_node` rebuild that reset the content's element state.
// ---------------------------------------------------------------------------

/// A view whose element carries observable state (`offset`, standing in for a
/// scroll offset or field contents) and a `build_count` that increments on
/// every fresh `View::build`. `rebuild` deliberately does NOT touch `offset`,
/// so a state-preserving in-place reconcile leaves it intact while a rebuild
/// (a fresh `build`) resets it to the view's declared initial value AND bumps
/// `build_count`. The two shared counters let the test distinguish
/// "reconciled in place" from "rebuilt fresh".
#[derive(Clone)]
struct StatefulRecorderView {
    /// Incremented once per `View::build` (i.e. once per fresh element).
    build_count: Arc<AtomicUsize>,
    /// Mirrors the live element's `offset` so the test can read it back
    /// without borrowing through the layer's type-erased element.
    offset_mirror: Arc<AtomicUsize>,
    /// The offset a freshly-built element starts at. A rebuild resets the
    /// element's `offset` to this; an in-place reconcile leaves the mutated
    /// value untouched.
    initial_offset: usize,
}

struct StatefulRecorderElement {
    id: ElementId,
    offset: usize,
    offset_mirror: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl StatefulRecorderElement {
    /// Simulate a state mutation (e.g. the user scrolling): bump the live
    /// `offset` and mirror it so the test can observe it.
    fn scroll_to(&mut self, offset: usize) {
        self.offset = offset;
        self.offset_mirror.store(offset, Ordering::SeqCst);
    }
}

impl View for StatefulRecorderView {
    type Element = StatefulRecorderElement;

    fn build(&self, _ctx: &mut crate::component::BuildContext) -> Self::Element {
        // A fresh element: count the build and seed the declared offset.
        self.build_count.fetch_add(1, Ordering::SeqCst);
        self.offset_mirror
            .store(self.initial_offset, Ordering::SeqCst);
        StatefulRecorderElement {
            id: ElementId::new(),
            offset: self.initial_offset,
            offset_mirror: self.offset_mirror.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(
        &self,
        element: &mut Self::Element,
        _ctx: &mut crate::component::BuildContext,
    ) -> bool {
        // In-place reconcile: refresh the shared handle but DELIBERATELY keep
        // the live `offset` — that is the element state a kind flip must
        // preserve. Re-mirror it so the test reads the surviving value.
        element.offset_mirror = self.offset_mirror.clone();
        element
            .offset_mirror
            .store(element.offset, Ordering::SeqCst);
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for StatefulRecorderElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // A small fixed box; just needs to be layout-able.
        constraints.constrain(Size::new(120.0, 40.0))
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

#[test]
fn popup_to_modal_flip_preserves_content_element_state() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    Lifecycle::on_mount(&mut layer, &mut mount_ctx);

    let build_count = Arc::new(AtomicUsize::new(0));
    let offset_mirror = Arc::new(AtomicUsize::new(0));
    let view = StatefulRecorderView {
        build_count: build_count.clone(),
        offset_mirror: offset_mirror.clone(),
        initial_offset: 0,
    };

    // 1. Show as a NON-BLOCKING popup. One fresh build.
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);
    let id = layer.show_with_options(
        OverlayKind::popup(anchor, Placement::BottomStart),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );
    assert_eq!(
        build_count.load(Ordering::SeqCst),
        1,
        "showing the popup builds the content exactly once"
    );

    // 2. Mutate the content's element state (simulate a scroll to offset 42).
    //    The stored element is wrapped in a ScrollBoundaryElement; descend
    //    through the boundary to reach the recorder.
    {
        let content = layer
            .element_for_mut(id)
            .expect("layer owns the overlay element")
            .as_any_mut()
            .downcast_mut::<crate::overlay::ScrollBoundaryElement>()
            .expect("overlay content is wrapped in a scroll boundary")
            .child_node_mut()
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<StatefulRecorderElement>()
            .expect("boundary wraps the recorder element");
        content.scroll_to(42);
    }
    assert_eq!(
        offset_mirror.load(Ordering::SeqCst),
        42,
        "precondition: the content's element state was mutated to 42"
    );

    // 3. Re-declare the SAME view (same content type) as a MODAL — a kind
    //    flip (non-blocking popup -> blocking modal) through `update_overlay`.
    let _ = layer.update_overlay(
        id,
        OverlayKind::Modal,
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        modal_options(),
    );

    // 4a. The content must NOT have been rebuilt: still exactly one build.
    //     A rebuild-on-flip would make this 2 (a fresh `build`).
    assert_eq!(
        build_count.load(Ordering::SeqCst),
        1,
        "popup<->modal flip must reconcile content in place, not rebuild it \
         fresh (build_count must stay 1)"
    );
    // 4b. The mutated element state must survive the flip. A rebuild would
    //     reset `offset` to the view's `initial_offset` (0).
    assert_eq!(
        offset_mirror.load(Ordering::SeqCst),
        42,
        "popup<->modal flip must preserve the content's element state \
         (scroll offset) across the kind change"
    );

    // 4c. Sanity: the flip actually installed the modal barrier (the
    //     kind-specific work that legitimately still happens), and the
    //     content stays boundary-wrapped after the flip.
    assert!(
        layer.barrier_for_mut(id).is_some(),
        "flipping to a modal must install a barrier"
    );
    assert!(
        is_scroll_boundary(
            layer
                .element_for(id)
                .expect("layer owns the overlay element")
        ),
        "modal content must stay wrapped in a scroll boundary after the flip"
    );
}

/// Overlay content that allocates element-local state (`use_state`),
/// mirroring any stateful popup body (search field, list selection, ...).
/// Build records the element's id so the test can probe `StateStorage`
/// without descending through the scroll-boundary wrapper.
struct StatefulOverlayContentView {
    built_id: Arc<Mutex<Option<ElementId>>>,
}

struct StatefulOverlayContentElement {
    element_id: ElementId,
}

impl View for StatefulOverlayContentView {
    type Element = StatefulOverlayContentElement;

    fn build(&self, ctx: &mut crate::component::BuildContext) -> Self::Element {
        let (_signal, _value) = ctx.element_state(0, || 0_u32);
        let element_id = ElementId::new();
        *self.built_id.lock().unwrap() = Some(element_id);
        StatefulOverlayContentElement { element_id }
    }

    fn rebuild(
        &self,
        _element: &mut Self::Element,
        _ctx: &mut crate::component::BuildContext,
    ) -> bool {
        false
    }
}

impl Element for StatefulOverlayContentElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.element_id
    }
}

/// Context-free `dismiss_all` teardown has no `LifecycleContext` at the call
/// site, so it relies on the storage
/// captured at `OverlayLayer::build`. That capture must reach the
/// unmount walk so dismissed overlay content drops its `use_state`
/// slots; `ElementId`s are never recycled, so a missed cleanup is a
/// permanent leak. This pins the build-capture conveyance.
#[test]
fn dismiss_all_cleans_overlay_content_state_storage() {
    // Runtime kept alive for the whole test — `unmount_overlay` needs a
    // live handle (the `test_mount_context` helper drops its runtime on
    // return).
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    let _rx = h.rx;
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), h.scheduler);

    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);

    // Build the layer THROUGH `OverlayLayer::build` — the conveyance under
    // test is the storage it captures from the build context.
    let mut layer = OverlayLayer.build(&mut build_ctx);
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    Lifecycle::on_mount(&mut layer, &mut mount_ctx);

    let built_id = Arc::new(Mutex::new(None));
    let view = StatefulOverlayContentView {
        built_id: built_id.clone(),
    };
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);
    layer.show_with_options(
        OverlayKind::popup(anchor, Placement::BottomStart),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    let content_id = built_id.lock().unwrap().expect("overlay content built");
    assert!(
        harness.storage.read().has_state_for(content_id),
        "precondition: the popup content's use_state slot exists"
    );

    layer.dismiss_all();

    assert!(
        !harness.storage.read().has_state_for(content_id),
        "dismiss_all must drop the dismissed content's use_state slot via \
         the storage captured at OverlayLayer::build"
    );
}

#[test]
fn constrain_to_window_returns_flipped_placement_on_overflow() {
    let window = Size::new(800.0, 600.0);
    let size = Size::new(120.0, 80.0);
    let anchor = Rect::from_xywh(400.0, 0.0, 40.0, 20.0); // Top overflows above
    let natural = Placement::Top.position(anchor, size, 4.0);
    let (_pos, resolved) = OverlayLayerElement::constrain_to_window(
        natural,
        size,
        window,
        Some((anchor, Placement::Top, 4.0)),
    );
    assert!(matches!(resolved, Placement::Bottom));
    let anchor2 = Rect::from_xywh(400.0, 300.0, 40.0, 20.0); // Top fits
    let natural2 = Placement::Top.position(anchor2, size, 4.0);
    let (_p2, resolved2) = OverlayLayerElement::constrain_to_window(
        natural2,
        size,
        window,
        Some((anchor2, Placement::Top, 4.0)),
    );
    assert!(matches!(resolved2, Placement::Top));
}

#[test]
fn callout_reserves_arrow_height_in_gap() {
    use crate::overlay::callout::{ArrowSpec, CalloutStyle};
    use crate::style::{Color, Shadow, Stroke};
    let style = CalloutStyle {
        fill: Color::rgba(0x11, 0x11, 0x1b, 0xff),
        border: Stroke::new(Color::WHITE, 1.0),
        corner_radius: 10.0,
        shadow: Shadow::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0x73)),
        arrow: ArrowSpec {
            base_width: 16.0,
            height: 8.0,
            edge_inset: 10.0,
        },
    };
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    // Anchor in the middle, plenty of room above and below.
    let anchor = Rect::from_xywh(300.0, 240.0, 40.0, 20.0);
    let content = search_popup("z");

    // Plain popup (no callout).
    let plain_kind = OverlayKind::Popup {
        anchor,
        placement: Placement::Bottom,
        width: crate::overlay::PopupWidth::Window,
        callout: None,
    };
    let plain_id = layer.show_with_options(
        plain_kind,
        &content,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // Callout popup.
    let callout_kind = OverlayKind::Popup {
        anchor,
        placement: Placement::Bottom,
        width: crate::overlay::PopupWidth::Window,
        callout: Some(style),
    };
    let callout_id = layer.show_with_options(
        callout_kind,
        &content,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // Run layout to compute bounds.
    let env2 = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env2, &transaction);
    layer.layout_overlays(&mut layout_ctx);

    let plain_y = layer.get(plain_id).unwrap().bounds.unwrap().origin.y;
    let callout_y = layer.get(callout_id).unwrap().bounds.unwrap().origin.y;

    // The callout popup should be pushed down by arrow.height (8.0) relative to
    // the plain one (both Bottom placement: top = anchor.bottom + gap).
    assert!(
        (callout_y - plain_y - style.arrow.height).abs() < 0.5,
        "callout should reserve arrow.height ({}) extra gap; plain_y={}, callout_y={}",
        style.arrow.height,
        plain_y,
        callout_y
    );
}

#[test]
fn origin_anim_field_snaps_first_then_tweens() {
    use crate::animation::{AnimatedField, AnimationSpec};
    use std::time::Duration;

    let mut field = AnimatedField::new(Point::ZERO);

    // Pre-attach snap: set_target with None snaps immediately.
    field.set_target(Point::new(10.0, 20.0), None);
    assert_eq!(field.value(), Point::new(10.0, 20.0));

    // Pre-attach tween: set_target with Some arms a deferred animation.
    let spec = AnimationSpec::ease_in_out(Duration::from_millis(150))
        .resolve(
            crate::animation::AnimationPolicy::Normal,
            crate::animation::AnimationChannel::Motion,
        )
        .unwrap();
    field.set_target(Point::new(60.0, 80.0), Some(spec));
    assert_eq!(*field.target(), Point::new(60.0, 80.0));
    // Deferred (pre-mount): is_animating reports true because endpoints differ
    // and last_animation is Some.
    assert!(
        field.is_animating(),
        "pre-attach deferred animation should report is_animating"
    );
}

#[test]
fn layer_unmount_detaches_origin_animation_and_remount_uses_new_scheduler_registry() {
    use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
    use crate::lifecycle::RuntimeContext;
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::SchedulerBinding;
    use std::time::Duration;

    let t0 = Instant::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let runtime_context = RuntimeContext::new(runtime.handle().clone());

    let make_scheduler = |now| {
        let clock = Arc::new(FakeAnimationClock::new(now)) as Arc<dyn AnimationClock>;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        (scheduler, registry, rx)
    };
    let (scheduler1, registry1, _rx1) = make_scheduler(t0);
    let mut mount1 =
        MountContext::with_runtime_context(runtime_context.clone(), Arc::clone(&scheduler1))
            .with_dirty_registry(Arc::clone(&registry1));

    let mut layer = OverlayLayerElement::new();
    let id = OverlayId::new(1);
    layer.add_overlay_child(id, empty_element(), None);
    Reconciler::mount_tree(&mut layer, &mut mount1);
    let layer_id = layer.id;
    layer.get_mut(id).unwrap().origin_anim.set_target(
        Point::new(100.0, 50.0),
        AnimationSpec::linear(Duration::from_millis(100)).resolve(
            crate::animation::AnimationPolicy::Normal,
            crate::animation::AnimationChannel::Motion,
        ),
    );
    scheduler1.handle_begin_frame(t0);
    scheduler1.handle_post_frame_callbacks();
    scheduler1.handle_begin_frame(t0 + Duration::from_millis(50));
    scheduler1.handle_post_frame_callbacks();
    assert!(registry1.is_paint_only(layer_id));
    let _ = registry1.drain_all();

    Reconciler::unmount_tree_with_cleanup(&mut layer, None, &runtime_context);
    assert!(layer.runtime.is_none());
    assert!(!layer.get(id).unwrap().origin_anim.is_attached());
    assert_eq!(scheduler1.transient_callback_count(), 0);
    scheduler1.handle_begin_frame(t0 + Duration::from_millis(75));
    scheduler1.handle_post_frame_callbacks();
    assert!(!registry1.is_dirty(layer_id));

    let remount_time = t0 + Duration::from_millis(100);
    let (scheduler2, registry2, _rx2) = make_scheduler(remount_time);
    let mut mount2 =
        MountContext::with_runtime_context(runtime_context.clone(), Arc::clone(&scheduler2))
            .with_dirty_registry(Arc::clone(&registry2));
    Reconciler::mount_tree(&mut layer, &mut mount2);
    assert!(layer.runtime.is_some());
    assert!(layer.get(id).unwrap().origin_anim.is_attached());

    scheduler2.handle_begin_frame(remount_time);
    scheduler2.handle_post_frame_callbacks();
    scheduler2.handle_begin_frame(remount_time + Duration::from_millis(50));
    scheduler2.handle_post_frame_callbacks();
    assert!(registry2.is_paint_only(layer_id));
    assert!(!registry1.is_dirty(layer_id));

    Reconciler::unmount_tree_with_cleanup(&mut layer, None, &runtime_context);
}

#[test]
fn child_bounds_stay_at_target_origin_during_reposition() {
    // A3: layout_overlays writes set_target on origin_anim.
    // entry.bounds and child_bounds must always use the TARGET origin,
    // never the animated transient (hit-test invariant).
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    // Anchor at bottom half of window so popup resolves above (Placement::Bottom).
    let anchor1 = Rect::from_xywh(100.0, 300.0, 120.0, 30.0);
    let kind1 = OverlayKind::Popup {
        anchor: anchor1,
        placement: Placement::Bottom,
        width: crate::overlay::PopupWidth::Window,
        callout: None,
    };
    let id = layer.show_with_options(
        kind1,
        &search_popup("q"),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // First layout pass.
    let env2 = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env2, &transaction);
    layer.layout_overlays(&mut layout_ctx);

    let entry = layer.get(id).unwrap();
    assert!(
        entry.placed_once,
        "placed_once must be true after first layout"
    );
    let bounds1 = entry.bounds.expect("bounds set by layout");
    // child_bounds at the content_idx must match entry.bounds.origin.
    let content_idx = entry.content_idx;
    assert_eq!(
        layer.child_bounds[content_idx].origin, bounds1.origin,
        "child_bounds origin must equal entry.bounds origin (target, not animated)"
    );

    // Move the anchor and re-run layout.
    let anchor2 = Rect::from_xywh(300.0, 300.0, 120.0, 30.0);
    let entry_mut = layer.get_mut(id).unwrap();
    entry_mut.kind = OverlayKind::Popup {
        anchor: anchor2,
        placement: Placement::Bottom,
        width: crate::overlay::PopupWidth::Window,
        callout: None,
    };
    let mut owner2 = crate::layout::LayoutOwner::new();
    let transaction2 = Transaction::default();
    let mut layout_ctx2 = LayoutCtx::for_test(&mut owner2, &env2, &transaction2);
    layer.layout_overlays(&mut layout_ctx2);

    let entry2 = layer.get(id).unwrap();
    let bounds2 = entry2.bounds.expect("bounds set by second layout");
    // Anchor moved right, so popup should have moved too.
    assert_ne!(
        bounds1.origin, bounds2.origin,
        "popup origin must change when anchor moves"
    );
    // child_bounds must still mirror the TARGET origin.
    assert_eq!(
        layer.child_bounds[content_idx].origin, bounds2.origin,
        "child_bounds origin must equal new target origin after reposition"
    );
    // origin_anim target must equal the new origin.
    assert_eq!(
        *entry2.origin_anim.target(),
        bounds2.origin,
        "origin_anim target must match entry.bounds.origin"
    );
}

fn test_callout_style() -> crate::overlay::callout::CalloutStyle {
    use crate::overlay::callout::{ArrowSpec, CalloutStyle};
    use crate::style::{Color, Shadow, Stroke};
    CalloutStyle {
        fill: Color::rgba(0x11, 0x11, 0x1b, 0xff),
        border: Stroke::new(Color::WHITE, 1.0),
        corner_radius: 10.0,
        shadow: Shadow::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0x73)),
        arrow: ArrowSpec {
            base_width: 16.0,
            height: 8.0,
            edge_inset: 10.0,
        },
    }
}

#[test]
fn callout_popup_renders_callout_path_and_content() {
    // A4: a popup with callout: Some(...) must render a Path with the
    // callout fill AND the content text.
    let style = test_callout_style();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    // Anchor low so popup resolves above (Placement::Top → beak Bottom).
    let anchor = Rect::from_xywh(200.0, 400.0, 60.0, 24.0);
    let kind = OverlayKind::Popup {
        anchor,
        placement: Placement::Top,
        width: crate::overlay::PopupWidth::Window,
        callout: Some(style),
    };
    layer.show_with_options(
        kind,
        &search_popup("z"),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    let primitives = render_layer(&mut layer);

    // (a) A closed fill-bearing Path with the callout fill.
    let has_callout_path = primitives.iter().any(|p| {
        if let Primitive::Path(path) = p {
            path.fill == Some(style.fill) && path.is_closed()
        } else {
            false
        }
    });
    assert!(
        has_callout_path,
        "expected a callout fill Path; primitives: {primitives:?}"
    );

    // (b) Content text present.
    assert!(
        primitive_contains_text(&primitives, "Searching z"),
        "content text must be rendered; primitives: {primitives:?}"
    );
}

#[test]
fn non_callout_popup_emits_no_callout_path() {
    // A4: a plain popup (callout: None) must NOT render a callout fill Path.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    let anchor = Rect::from_xywh(200.0, 400.0, 60.0, 24.0);
    let kind = OverlayKind::Popup {
        anchor,
        placement: Placement::Top,
        width: crate::overlay::PopupWidth::Window,
        callout: None,
    };
    let callout_fill = Color::rgba(0x11, 0x11, 0x1b, 0xff);
    layer.show_with_options(
        kind,
        &search_popup("plain"),
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    let primitives = render_layer(&mut layer);

    // No callout fill Path for a plain (no-callout) popup.
    let has_callout_path = primitives.iter().any(|p| {
        if let Primitive::Path(path) = p {
            path.fill == Some(callout_fill) && path.is_closed()
        } else {
            false
        }
    });
    assert!(
        !has_callout_path,
        "plain popup must not emit a callout fill Path"
    );

    // Content still renders.
    assert!(
        primitive_contains_text(&primitives, "Searching plain"),
        "content text must still render for plain popup"
    );
}

#[test]
fn follow_cursor_tooltip_snaps_on_relocation() {
    // Verify the snap gate: a follow_cursor tooltip must snap (no easing) on
    // every placement — including the *second* one when `placed_once` is true —
    // whereas a plain tooltip eases on its second placement.
    //
    // Observable pre-attach: `origin_anim.is_animating()` is false after a snap
    // (`set_target(_, None)`) and true after a tween (`set_target(_, Some(spec))`).
    use std::time::Duration;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    // Build a follow_cursor tooltip: placement Point(A) simulates cursor at A.
    let origin_a = Point::new(50.0, 100.0);
    let kind_a = OverlayKind::Tooltip {
        anchor: Rect::from_xywh(origin_a.x, origin_a.y, 0.0, 0.0),
        placement: Placement::Point(origin_a),
        delay: Duration::from_millis(0),
        width: crate::overlay::PopupWidth::Window,
        callout: None,
        follow_cursor: true,
    };
    let id = layer.show_with_options(
        kind_a,
        &search_popup("cursor-tip"),
        &mut build_ctx,
        &mut mount_ctx,
        no_barrier_options(),
    );

    // First layout pass — snaps regardless (placed_once was false).
    let env2 = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env2, &transaction);
    layer.layout_overlays(&mut layout_ctx);

    let entry = layer.get(id).unwrap();
    assert!(
        entry.placed_once,
        "placed_once must be true after first layout"
    );
    // After the first placement the field must not be animating (snapped).
    assert!(
        !entry.origin_anim.is_animating(),
        "first placement must snap (is_animating must be false)"
    );

    // Move the cursor to a new position B and re-run layout.
    let origin_b = Point::new(300.0, 250.0);
    let entry_mut = layer.get_mut(id).unwrap();
    entry_mut.kind = OverlayKind::Tooltip {
        anchor: Rect::from_xywh(origin_b.x, origin_b.y, 0.0, 0.0),
        placement: Placement::Point(origin_b),
        delay: Duration::from_millis(0),
        width: crate::overlay::PopupWidth::Window,
        callout: None,
        follow_cursor: true,
    };
    let mut owner2 = crate::layout::LayoutOwner::new();
    let transaction2 = Transaction::default();
    let mut layout_ctx2 = LayoutCtx::for_test(&mut owner2, &env2, &transaction2);
    layer.layout_overlays(&mut layout_ctx2);

    let entry2 = layer.get(id).unwrap();
    // placed_once is true here, so a plain tooltip would receive an easing spec
    // (is_animating == true). A follow_cursor tooltip must override that and snap
    // (is_animating == false).
    assert!(
        !entry2.origin_anim.is_animating(),
        "second placement of a follow_cursor tooltip must snap, not ease \
         (is_animating must be false even though placed_once is true)"
    );
    // The target must have advanced to the new origin.
    assert_eq!(
        *entry2.origin_anim.target(),
        entry2.bounds.expect("bounds set by second layout").origin,
        "origin_anim target must match the new placement origin"
    );
}

// --- OverlayChange axis classification (audit C-019) ---

#[test]
fn update_overlay_classifies_same_variant_anchor_move_as_positional() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    let view = search_popup("s");
    let id = layer.show_with_options(
        OverlayKind::popup(
            Rect::from_xywh(10.0, 10.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // Same content, same variant, same policies — only the anchor moved:
    // the follow-cursor shape. Must be positional-only so the container
    // repositions without a full-window relayout.
    let change = layer.update_overlay(
        id,
        OverlayKind::popup(
            Rect::from_xywh(60.0, 40.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );

    assert!(
        change.positional,
        "anchor move with unchanged interaction policy must report the positional axis"
    );
    assert!(
        !change.structural,
        "anchor move with unchanged content/policies must not report structural"
    );
}

#[test]
fn update_overlay_classifies_kind_class_flip_and_policy_change_as_structural() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);

    let view = search_popup("s");
    let id = layer.show_with_options(
        OverlayKind::popup(anchor, Placement::BottomStart),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // Dismiss-policy flip from the explicit popup options used above:
    // barrier/interaction contract changed.
    let change = layer.update_overlay(
        id,
        OverlayKind::popup(anchor, Placement::BottomStart),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        no_barrier_options(),
    );
    assert!(
        change.structural,
        "dismiss-policy change must report the structural axis"
    );

    // Popup -> modal variant flip (policies held at the previous stage's
    // values so only the kind class changes): barrier install, focus trap.
    let change = layer.update_overlay(
        id,
        OverlayKind::Modal,
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        modal_options_without_outside_dismiss(),
    );
    assert!(
        change.structural,
        "kind-class flip must report the structural axis"
    );
    assert!(
        !change.positional,
        "kind-class flip is not a positional move"
    );
}

// --- update_overlay_presentation: the kind-only path (audit C-019) ---

#[test]
fn update_overlay_presentation_classifies_axes_like_update_overlay() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let anchor = Rect::from_xywh(10.0, 10.0, 120.0, 30.0);

    let view = search_popup("s");
    let id = layer.show_with_options(
        OverlayKind::popup(anchor, Placement::BottomStart),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );

    // Same-variant anchor move: positional only — the follow-cursor shape.
    let change = layer.update_overlay_presentation(
        id,
        OverlayKind::popup(
            Rect::from_xywh(60.0, 40.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );
    assert!(change.positional && !change.structural);

    // Identical re-emit: no change on either axis.
    let change = layer.update_overlay_presentation(
        id,
        OverlayKind::popup(
            Rect::from_xywh(60.0, 40.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );
    assert_eq!(change, OverlayChange::NONE);

    // Dismiss-policy flip: structural.
    let change = layer.update_overlay_presentation(
        id,
        OverlayKind::popup(
            Rect::from_xywh(60.0, 40.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &mut mount_ctx,
        no_barrier_options(),
    );
    assert!(change.structural && !change.positional);

    // Popup -> modal presentation flip together with an explicit barrier
    // policy change is structural and must install that requested barrier.
    let change = layer.update_overlay_presentation(
        id,
        OverlayKind::Modal,
        &mut mount_ctx,
        modal_options_without_outside_dismiss(),
    );
    assert!(change.structural && !change.positional);
    assert!(
        layer.barrier_for_mut(id).is_some(),
        "a barrier-relevant presentation update must sync the barrier"
    );
    assert!(layer.has_blocking_overlay());
}

#[test]
fn update_overlay_presentation_kind_class_flip_is_structural_with_unchanged_policies() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);
    let options = no_barrier_options();

    let view = search_popup("s");
    let id = layer.show_with_options(
        OverlayKind::popup(
            Rect::from_xywh(10.0, 10.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        options,
    );

    let change = layer.update_overlay_presentation(id, OverlayKind::Modal, &mut mount_ctx, options);

    assert!(
        change.structural,
        "popup -> modal geometry needs a scoped overlay-island relayout even when barrier, focus, and content are unchanged"
    );
    assert!(!change.positional, "a geometry-class flip is not a move");
}

#[test]
fn update_overlay_presentation_skips_barrier_sync_when_nothing_barrier_relevant_changed() {
    // The steady-state re-emit of an unchanged modal must not touch the
    // live barrier: in-flight interaction state (a pending backdrop
    // press -> dismiss request) survives verbatim because no fresh
    // barrier is built or synced at all. Avoiding even an unmounted
    // throwaway BarrierElement per update is the audit C-019 waste this
    // path removes.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    let view = search_popup("s");
    let id = layer.show_with_options(
        OverlayKind::Modal,
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        modal_options(),
    );
    layer
        .barrier_for_mut(id)
        .expect("modal installs a barrier")
        .request_dismiss();

    let change =
        layer.update_overlay_presentation(id, OverlayKind::Modal, &mut mount_ctx, modal_options());

    assert_eq!(
        change,
        OverlayChange::NONE,
        "an identical modal re-emit is no change on either axis"
    );
    assert!(
        layer.has_dismiss_request(),
        "the live barrier's pending dismiss request must survive a \
         presentation-only update untouched"
    );
}

#[test]
fn update_overlay_presentation_updates_entry_kind_without_touching_content() {
    // The presentation path owns kind / dismiss metadata but must leave
    // the content subtree alone: same content element, no dirty marks
    // forced onto it, bounds still owned by layout_overlays.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut layer = OverlayLayerElement::new();
    let window_size = Size::new(640.0, 480.0);
    layer.set_window_size(window_size);

    let view = search_popup("s");
    let id = layer.show_with_options(
        OverlayKind::popup(
            Rect::from_xywh(10.0, 10.0, 120.0, 30.0),
            Placement::BottomStart,
        ),
        &view,
        &mut build_ctx,
        &mut mount_ctx,
        popup_options(),
    );
    // Settle the freshly-built subtree, then clear its dirty flags so
    // the post-update assertion sees a clean baseline.
    let _ = render_layer(&mut layer);
    fn clear_flags_recursive(element: &mut dyn AnyElement) {
        if let Some(flags) = element.dirty_flags_mut() {
            flags.clear_all();
        }
        for child in element.children_mut() {
            clear_flags_recursive(child.as_element_mut());
        }
    }
    clear_flags_recursive(layer.element_for_mut(id).expect("content present"));
    let element_id_before = layer.element_for(id).expect("content present").element_id();

    let moved = OverlayKind::popup(
        Rect::from_xywh(60.0, 40.0, 120.0, 30.0),
        Placement::BottomStart,
    );
    let _ = layer.update_overlay_presentation(
        id,
        moved.clone(),
        &mut mount_ctx,
        OverlayShowOptions::default(),
    );

    assert_eq!(
        layer.get(id).expect("entry present").kind,
        moved,
        "the entry's kind must adopt the re-emitted placement"
    );
    let content = layer.element_for(id).expect("content present");
    assert_eq!(
        content.element_id(),
        element_id_before,
        "the content element must be preserved, not rebuilt"
    );
    assert!(
        !content.dirty_flags().any_rebuild_dirty(),
        "a presentation-only update must not force-mark the content \
         subtree rebuild-dirty (the always-dirty island)"
    );
}
