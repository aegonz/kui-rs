use super::*;
use crate::DynView;
use crate::Reactive;
use crate::SymbolDocument;
use crate::accessibility::ROOT_NODE_ID;
use crate::component::{
    AnimationModifiers, AnyView, Element, Empty, EventHandler, EventTimestamp, Focusable, HStack,
    InputEvent, InteractionModifiers, LayoutModifiers, PointerSignalEvent, RectView, SceneScope,
    SceneSwitch, SymbolView, TextField, TextFieldStyle, TextView, VStack, View, VisualModifiers,
};
use crate::composites::{Button, Checkbox, ScrollView, Switch};
use crate::damage::PrimitiveDamageTracker;
use crate::environment::{SystemColorScheme, ThemeController, ThemeMode, ThemeSelection};
use crate::input::{
    Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey, PhysicalKeyCode,
};
use crate::overlay::OverlayKind;
use crate::reactive::ReactiveContext;
use crate::state::{Binding, Observable};
use crate::style::{Color, Stroke};
use crate::text::TextMeasurer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

mod accessibility;
mod accessibility_actions;
mod accessibility_deferral;
mod accessibility_gate;
mod anchored_overlay_frames;
mod auto_focus;
mod capture_revocation;
mod children_built_during_a_rebuild;
mod clean_rebuild_allocations;
mod cursor_pipeline;
mod event_path_id_verification;
mod exclusive_session_conformance;
mod fired_demand;
mod focus_management;
mod frame_work;
mod gesture_claimed_release;
mod hover_contract;
mod hover_reactions_in_frame;
mod ime;
mod interaction_state_capture;
mod keyboard_commands;
mod latched_gesture_routing;
mod layout_owner_retirement;
mod legacy_leaf_outcomes;
mod list_and_disclosure_reconcile;
mod long_press_deadline;
mod marks_without_dirty_flags;
mod modal_lifecycle;
mod outside_press_blur;
mod overlay_content_builds;
mod overlay_stack;
mod overlays_and_state;
mod paint_behind_a_rebuild_mark;
mod per_frame_walk_gates;
mod pop_intercept;
mod routing_gap_windows;
mod scene_focus;
mod scoped_incremental_layout;
mod scroll_signals;
mod scrollbar_interaction;
mod session_dispatch_outcomes;
mod snapshots_and_audit;
mod spatial_index_skip;
mod text_field;
mod tooltips;
mod wrapper_dispatch;

/// Create test runtime handle and wake slot.
fn test_runtime_and_channel() -> (tokio::runtime::Handle, Arc<crate::app::wake::WakeSlot>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let tx = crate::app::wake::WakeSlot::new();
    (runtime.handle().clone(), tx)
}

/// Mark the retained root of a deliberately non-reactive custom-view fixture.
/// Production descriptions use exact reactive source routes; topology/cache
/// tests sometimes mutate an `Atomic*` behind a custom `View` and therefore
/// mark that fixture's exact retained target explicitly.
fn mark_fixture_root_dirty(container: &mut ViewContainer) {
    let root_id = container
        .reconciler
        .root()
        .expect("mounted fixture has a root")
        .element_id();
    container.dirty_registry.mark_dirty(root_id);
}

/// Create a test container with an empty view factory.
fn test_container() -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty));
    ViewContainer::new(view_factory, handle, tx)
}

/// Create a test container with a custom environment.
fn test_container_with_env(env: Environment) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty));
    ViewContainer::with_environment(view_factory, env, handle, tx)
}

#[test]
fn resize_updates_viewport_metrics_and_rebuilds_only_on_size_class_change() {
    let mut container = test_container();

    container.resize(Size::new(250.0, 200.0));
    assert_eq!(
        container
            .environment()
            .get::<crate::responsive::ViewportMetrics>()
            .expect("viewport metrics")
            .logical_size,
        Size::new(250.0, 200.0)
    );
    assert!(container.needs_rebuild());
    container.rebuild();
    container.layout();
    assert!(!container.needs_rebuild());

    container.resize(Size::new(300.0, 200.0));
    assert!(!container.needs_rebuild());
    assert!(container.needs_layout());

    container.resize(Size::new(500.0, 200.0));
    assert!(container.needs_rebuild());
}

/// Capture and `PointerSession::holder` routing read element ids out of
/// `id_to_path`, not the spatial R-tree. An element that opts out of
/// pointer hit testing (passive primitives, layout containers, etc.)
/// must still be reachable through that index, otherwise a session whose
/// holder is a non-hit-testing ancestor silently fails to resolve
/// mid-gesture.
///
/// `TextView` and `VStack` both return `false` from
/// `participates_in_hit_testing`, so before this guarantee was in place
/// this tree built with zero entries in `id_to_path`.
#[test]
fn id_to_path_indexes_elements_that_skip_hit_testing() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            TextView::new("first"),
            TextView::new("second"),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();

    assert!(
        container.id_to_path_len() > 0,
        "id_to_path must index non-hit-testing elements (VStack/Text)",
    );
}

fn tooltip_test_icon() -> Arc<SymbolDocument> {
    Arc::new(
        SymbolDocument::from_svg(
            r##"<svg width="16" height="16" viewBox="0 0 16 16">
                <path d="M2 2 H14 V14 H2 Z" fill="#fff"/>
            </svg>"##,
        )
        .expect("test icon should parse"),
    )
}

fn keyboard_text_event(text: &str) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: text
                .chars()
                .next()
                .map(Key::Character)
                .unwrap_or(Key::Character(' ')),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: Some(text.to_string()),
        },
        timestamp: EventTimestamp::now(),
    }
}

fn keyboard_key_event(key: Key, physical_key: PhysicalKey, modifiers: Modifiers) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key,
            physical_key,
            modifiers,
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

fn primary_shortcut_modifiers() -> Modifiers {
    let mut modifiers = Modifiers::empty();
    #[cfg(target_os = "macos")]
    {
        modifiers.super_key = true;
    }
    #[cfg(not(target_os = "macos"))]
    {
        modifiers.control = true;
    }
    modifiers
}

fn click_left(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
}

fn cursor_rects(primitives: &[Primitive]) -> Vec<Rect> {
    let mut rects = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect) if rect.bounds.width() == 1.0 => {
                rects.push(rect.world_bounds());
            }
            Primitive::Group(group) => rects.extend(cursor_rects(&group.primitives)),
            _ => {}
        }
    }
    rects
}

/// The owned `render_owned_snapshot()` extraction must yield primitives,
/// ids, boundary slices, and a layer tree byte-identical to the borrowed
/// `render_recorded()` view for the same static scene. This is the
/// owned-snapshot seam that Phase 1/2 build on: the owned copy is what
/// crosses to the (future) render thread, so it must reproduce the
/// borrowed recording exactly.
#[test]
fn render_owned_snapshot_matches_borrowed_recording() {
    use crate::composites::RepaintBoundary;
    use crate::render::RecordedPrimitives;

    let (handle, tx) = test_runtime_and_channel();
    // A `RepaintBoundary` makes the renderer emit boundary slices and a
    // layer tree, so the extraction is exercised against all four fields,
    // not just the flat primitive stream.
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            RectView::filled(Color::RED),
            RepaintBoundary::new(VStack::new((
                TextView::new("alpha"),
                RectView::filled(Color::BLUE),
            ))),
            TextView::new("omega"),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    // Warm the RepaintBoundary cache so both renders below take the
    // steady-state cache-hit path. The first render of a boundary is a
    // cache miss (`cache_hit: false`); every render after is a hit. We
    // compare two steady-state frames, so prime the cache first to avoid
    // the miss→hit transition tripping the BoundarySlice equality.
    let _ = container.render_recorded();

    // Owned extraction.
    let snapshot = container.render_owned_snapshot();

    // Borrowed recording of the same (deterministic, static) scene.
    let recorded = container.render_recorded();
    assert_eq!(
        snapshot.primitives.as_slice(),
        recorded.primitives(),
        "owned primitives must equal borrowed recording"
    );
    assert_eq!(
        snapshot.primitive_ids.as_slice(),
        recorded.ids(),
        "owned primitive ids must equal borrowed recording"
    );
    assert_eq!(
        snapshot.boundary_slices.as_slice(),
        recorded.boundary_slices(),
        "owned boundary slices must equal borrowed recording"
    );
    assert_eq!(
        snapshot.layer_root.is_some(),
        recorded.layer_tree().is_some(),
        "owned layer-tree presence must match borrowed recording"
    );
    assert!(
        !snapshot.boundary_slices.is_empty(),
        "scene with a RepaintBoundary should record at least one slice",
    );

    // And the owned copy must reconstruct a borrowed `RecordedPrimitives`
    // that drives the damage pipeline identically.
    let reborrowed = RecordedPrimitives::with_layer_tree(
        &snapshot.primitives,
        &snapshot.primitive_ids,
        &snapshot.boundary_slices,
        snapshot.layer_root.as_ref(),
    );
    assert_eq!(reborrowed.len(), recorded.len());
}

fn rects_with_fill(primitives: &[Primitive], fill: Color) -> Vec<Rect> {
    let mut rects = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect) if rect.fill == Some(crate::style::Paint::Solid(fill)) => {
                rects.push(rect.world_bounds());
            }
            Primitive::Group(group) => rects.extend(rects_with_fill(&group.primitives, fill)),
            _ => {}
        }
    }
    rects
}

fn rects_with_stroke(primitives: &[Primitive], stroke: Stroke) -> Vec<Rect> {
    let mut rects = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect) if rect.stroke == Some(stroke) => {
                rects.push(rect.world_bounds());
            }
            Primitive::Group(group) => rects.extend(rects_with_stroke(&group.primitives, stroke)),
            _ => {}
        }
    }
    rects
}

fn primitive_contains_text(primitives: &[Primitive], text: &str) -> bool {
    primitives.iter().any(|primitive| match primitive {
        Primitive::Text(text_primitive) => &text_primitive.content[..] == text,
        Primitive::Group(group) => primitive_contains_text(&group.primitives, text),
        _ => false,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestPalette {
    A,
    B,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestScene {
    Login,
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TestTheme(&'static str);

fn test_theme_controller() -> ThemeController<TestPalette, TestTheme> {
    ThemeController::new(
        ThemeSelection::new(ThemeMode::System, TestPalette::A),
        SystemColorScheme::Dark,
        |selection, system| match (selection.palette, system) {
            (TestPalette::A, SystemColorScheme::Dark) => TestTheme("a-dark"),
            (TestPalette::A, SystemColorScheme::Light) => TestTheme("a-light"),
            (TestPalette::B, SystemColorScheme::Dark) => TestTheme("b-dark"),
            (TestPalette::B, SystemColorScheme::Light) => TestTheme("b-light"),
        },
    )
}

#[test]
fn test_container_new() {
    let container = test_container();

    assert!(container.needs_rebuild());
    assert!(container.needs_layout());
    assert_eq!(container.size(), Size::ZERO);
}

#[test]
fn full_tree_reconcile_requests_name_their_environment_cause() {
    let factory: ViewFactory = Box::new(|| Box::new(Empty));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let tx = crate::app::wake::WakeSlot::new();
    let mut container = ViewContainer::new(factory, runtime.handle().clone(), tx);

    assert!(container.needs_rebuild());
    assert_eq!(container.pending_full_tree_reconcile_reason(), None);
    container.rebuild();
    assert_eq!(container.pending_full_tree_reconcile_reason(), None);

    let _ = container.environment_mut();
    assert_eq!(
        container.pending_full_tree_reconcile_reason(),
        Some(FullTreeReconcileReason::Environment)
    );
}

#[test]
fn resize_only_forces_root_reconcile_when_size_class_changes() {
    let factory: ViewFactory = Box::new(|| Box::new(Empty));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let tx = crate::app::wake::WakeSlot::new();
    let mut container = ViewContainer::new(factory, runtime.handle().clone(), tx);
    container.rebuild();

    container.resize(Size::new(250.0, 100.0));
    assert_eq!(
        container.pending_full_tree_reconcile_reason(),
        Some(FullTreeReconcileReason::SizeClass)
    );
    container.rebuild();

    container.resize(Size::new(300.0, 120.0));
    assert_eq!(container.pending_full_tree_reconcile_reason(), None);
}

#[test]
fn container_installs_theme_controller_and_syncs_selection_changes() {
    let mut container = test_container();
    let controller = test_theme_controller();

    container.set_theme_controller(controller.erased());
    assert_eq!(
        container
            .environment()
            .app_theme::<TestTheme>()
            .map(|t| t.0),
        Some("a-dark")
    );

    controller.set_palette(TestPalette::B);

    assert!(container.sync_theme_controller());
    assert_eq!(
        container
            .environment()
            .app_theme::<TestTheme>()
            .map(|t| t.0),
        Some("b-dark")
    );
    assert!(container.needs_rebuild());
    assert!(container.needs_layout());
}

#[test]
fn container_reacts_to_system_theme_only_for_system_mode() {
    let mut container = test_container();
    let controller = test_theme_controller();
    container.set_theme_controller(controller.erased());

    assert!(container.set_system_color_scheme(SystemColorScheme::Light));
    assert_eq!(
        container
            .environment()
            .app_theme::<TestTheme>()
            .map(|t| t.0),
        Some("a-light")
    );

    controller.set_mode(ThemeMode::Dark);
    assert!(container.sync_theme_controller());
    assert!(!container.set_system_color_scheme(SystemColorScheme::Dark));
}

/// The frame a theme switch asks for applies it whole: its `rebuild()`
/// installs the theme and reconciles the tree, so it asks for no frame
/// after it, which would draw the same pixels again. A switch applied
/// outside a frame (a system scheme change from a window event) still gets
/// the frame that reconciles it, through the controller's request to the
/// container's attached signal, and that frame asks for no other either.
#[test]
fn the_frame_that_applies_a_theme_switch_asks_for_no_other() {
    use crate::frame::Lane;

    let mut container = test_container();
    let controller = test_theme_controller();
    container.set_theme_controller(controller.erased());
    container.rebuild();
    container.layout();
    let scheduler = Arc::clone(container.scheduler());
    let _ = scheduler.fire_at(scheduler.current_frame_time());
    assert!(
        scheduler.requested_lanes().is_empty(),
        "the setup's requests are spent"
    );

    controller.set_palette(TestPalette::B);
    let fired = scheduler.fire_at(scheduler.current_frame_time());
    assert!(
        fired.lanes.contains(Lane::Rebuild),
        "the switch asks for a Rebuild frame"
    );
    assert!(container.rebuild(), "that frame reconciles the tree");
    assert_eq!(
        container
            .environment()
            .app_theme::<TestTheme>()
            .map(|t| t.0),
        Some("b-dark")
    );
    assert_eq!(
        container.pending_full_tree_reconcile_reason(),
        None,
        "the frame's own rebuild took the reconcile"
    );
    assert!(
        scheduler.requested_lanes().is_empty(),
        "the frame that applies the switch asks for no other"
    );

    // A system scheme change arrives as a window event, outside a frame.
    assert!(container.set_system_color_scheme(SystemColorScheme::Light));
    assert_eq!(
        container.pending_full_tree_reconcile_reason(),
        Some(FullTreeReconcileReason::Theme)
    );
    let fired = scheduler.fire_at(scheduler.current_frame_time());
    assert!(
        fired.lanes.contains(Lane::Rebuild),
        "outside a frame the switch asks for the frame that reconciles it"
    );
    assert!(container.rebuild(), "that frame reconciles the tree");
    assert_eq!(
        container
            .environment()
            .app_theme::<TestTheme>()
            .map(|t| t.0),
        Some("b-light")
    );
    assert_eq!(container.pending_full_tree_reconcile_reason(), None);
    assert!(
        scheduler.requested_lanes().is_empty(),
        "that frame asks for no other"
    );
}

#[test]
fn test_container_with_environment() {
    let env = Environment::new();
    let container = test_container_with_env(env);

    assert!(container.needs_rebuild());
}

#[test]
fn test_container_resize() {
    let mut container = test_container();

    container.needs_layout = false;
    container.resize(Size::new(800.0, 600.0));

    assert_eq!(container.size(), Size::new(800.0, 600.0));
    assert!(container.needs_layout());
}

#[test]
fn test_container_resize_same_size() {
    let mut container = test_container();

    container.resize(Size::new(800.0, 600.0));
    container.needs_layout = false;

    // Same size should not trigger layout
    container.resize(Size::new(800.0, 600.0));
    assert!(!container.needs_layout());
}

#[test]
fn test_container_rebuild() {
    let mut container = test_container();

    // View factory should create element tree
    let rebuilt = container.rebuild();

    assert!(rebuilt);
    assert!(!container.needs_rebuild());
    assert!(container.needs_layout()); // Tree changed, needs layout
}

#[test]
fn test_container_layout() {
    let mut container = test_container();

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();

    let size = container.layout();

    assert!(!container.needs_layout());
    // The reconciler root is the synthetic OverlayHostElement, which
    // fills the full window proposal so the overlay layer's full-window
    // barriers and centered modals always have a non-zero parent rect
    // to lay against.
    assert_eq!(size, Size::new(800.0, 600.0));
}

#[test]
fn test_container_render() {
    let mut container = test_container();

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let primitives = container.render();

    // Empty view should produce no primitives
    assert!(primitives.is_empty());
}

#[test]
fn set_clipboard_overrides_the_default_backend() {
    use crate::app::MemoryClipboardService;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    let installed = MemoryClipboardService::shared();
    container.set_clipboard(Arc::clone(&installed));

    let got = container.clipboard().expect("clipboard installed");
    assert!(
        Arc::ptr_eq(got, &installed),
        "clipboard() must return the Arc that was just installed"
    );
}

/// Audit C7 measurement gate: steady-state allocations/frame through the
/// produce path, fresh vs recycled, on a representative dense scene
/// (120 primitives: 40 rows of rect/text/rect under a RepaintBoundary).
///
/// Recorded on this scene at landing time (50-frame steady state):
/// fresh `render_owned_snapshot()` = 85.0 allocs/frame; recycled
/// round-trip (mailbox shell pool) = 82.0 allocs/frame — the three
/// full-stream Vec allocations and their cross-thread frees are gone;
/// the remainder is per-element deep-clone of text content plus
/// recording-pass internals, which recycling cannot (and should not)
/// elide. The assertion pins the differential, not the absolute counts,
/// so allocator-count drift in unrelated code does not flake this test.
#[test]
fn c7_snapshot_recycling_saves_the_stream_allocations() {
    use crate::alloc_counter::AllocSnapshot;
    use crate::composites::RepaintBoundary;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        type Row = HStack<(RectView, TextView, RectView)>;
        fn row(i: u32) -> Row {
            HStack::new((
                RectView::filled(Color::RED).size(20.0, 4.0),
                TextView::new(format!("row {i}")),
                RectView::filled(Color::BLUE).size(20.0, 4.0),
            ))
        }
        fn block(base: u32) -> VStack<(Row, Row, Row, Row, Row)> {
            VStack::new((
                row(base),
                row(base + 1),
                row(base + 2),
                row(base + 3),
                row(base + 4),
            ))
        }
        Box::new(RepaintBoundary::new(VStack::new((
            block(0),
            block(5),
            block(10),
            block(15),
            block(20),
            block(25),
            block(30),
            block(35),
        ))))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 800.0));
    container.rebuild();
    container.layout();
    let _ = container.render_owned_snapshot(); // warm
    let warm = container.render_owned_snapshot();
    let prim_count = warm.primitives.len();
    drop(warm);

    let n: usize = 50;
    // BEFORE shape: fresh extraction per frame (three to_vec copies).
    let before_fresh = AllocSnapshot::current_thread();
    for _ in 0..n {
        let snapshot = container.render_owned_snapshot();
        drop(snapshot);
    }
    let fresh = AllocSnapshot::current_thread().delta_since(before_fresh);

    // AFTER shape: the production round-trip — publish into the mailbox,
    // the consumer recycles the spent shell, the producer reuses it.
    let mailbox = crate::app::frame_mailbox::FrameMailbox::new();
    // Seed the pool the way steady state does (one in-flight shell) and
    // run two warm-up round-trips so one-time costs (pool-Vec growth)
    // fall outside the measured window.
    mailbox.recycle_shell(container.render_owned_snapshot());
    for _ in 0..2 {
        let shell = mailbox.take_shell();
        let snapshot = container.render_owned_snapshot_reusing(shell);
        if let Some(displaced) = mailbox
            .publish(snapshot, crate::metrics::metrics())
            .expect("test mailbox is live")
        {
            mailbox.recycle_shell(displaced);
        }
        if let Some(spent) = mailbox.take_latest() {
            mailbox.recycle_shell(spent);
        }
    }
    let before_reuse = AllocSnapshot::current_thread();
    for _ in 0..n {
        let shell = mailbox.take_shell();
        let snapshot = container.render_owned_snapshot_reusing(shell);
        if let Some(displaced) = mailbox
            .publish(snapshot, crate::metrics::metrics())
            .expect("test mailbox is live")
        {
            mailbox.recycle_shell(displaced);
        }
        // Consumer side: dequeue and recycle (riders are already None on
        // these frames).
        if let Some(spent) = mailbox.take_latest() {
            mailbox.recycle_shell(spent);
        }
    }
    let reused = AllocSnapshot::current_thread().delta_since(before_reuse);

    println!(
        "C7: {prim_count} primitives/frame over {n} frames — fresh {:.1} allocs/frame, recycled {:.1} allocs/frame",
        fresh.allocs as f64 / n as f64,
        reused.allocs as f64 / n as f64,
    );
    assert!(
        reused.allocs + 3 * n <= fresh.allocs,
        "recycling must save ≥3 stream-Vec allocations per frame \
         (fresh {} vs recycled {} across {n} frames)",
        fresh.allocs,
        reused.allocs,
    );
}

/// Audit C7: the reusing extraction must produce content identical to the
/// fresh one while reusing the shell's buffers — zero allocations on the
/// steady-state produce path for a text-free scene (text primitives clone
/// their heap content either way; the three stream `Vec`s are what the
/// recycling eliminates).
#[test]
fn render_owned_snapshot_reusing_matches_fresh_without_allocating() {
    use crate::alloc_counter::AllocSnapshot;
    use crate::composites::RepaintBoundary;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            RectView::filled(Color::RED).size(80.0, 20.0),
            RepaintBoundary::new(VStack::new((
                RectView::filled(Color::GREEN).size(80.0, 20.0),
                RectView::filled(Color::BLUE).size(80.0, 20.0),
            ))),
            RectView::filled(Color::BLACK).size(80.0, 20.0),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let _ = container.render_owned_snapshot(); // warm the boundary cache

    // Fresh extraction allocates the three stream Vecs every frame.
    let fresh = container.render_owned_snapshot();
    assert!(
        !fresh.primitives.is_empty(),
        "precondition: the scene records primitives"
    );
    let before_fresh = AllocSnapshot::current_thread();
    let fresh_again = container.render_owned_snapshot();
    let fresh_allocs = AllocSnapshot::current_thread()
        .delta_since(before_fresh)
        .allocs;
    assert!(
        fresh_allocs >= 3,
        "precondition: the fresh path allocates the three stream Vecs, got {fresh_allocs}"
    );

    // The reusing extraction recycles a same-scene shell: identical
    // content, zero allocations.
    let shell = fresh;
    let before_reuse = AllocSnapshot::current_thread();
    let reused = container.render_owned_snapshot_reusing(Some(shell));
    let reuse_allocs = AllocSnapshot::current_thread()
        .delta_since(before_reuse)
        .allocs;
    assert_eq!(
        reused.primitives, fresh_again.primitives,
        "reused snapshot must carry identical primitives"
    );
    assert_eq!(reused.primitive_ids, fresh_again.primitive_ids);
    assert_eq!(reused.boundary_slices, fresh_again.boundary_slices);
    // The recording pass itself allocates a little (boundary-layer
    // assembly) on both paths; the claim under test is the SNAPSHOT
    // copies: reuse must eliminate at least the three full-stream Vec
    // allocations the fresh path pays.
    assert!(
        reuse_allocs + 3 <= fresh_allocs,
        "reusing a shell must save the three stream-Vec allocations \
         (fresh {fresh_allocs}, reuse {reuse_allocs}; audit C7)"
    );
}

/// Audit C-017: the reusing extraction must MOVE the recorded stream
/// into the shell, not re-clone it element by element. Pointer identity
/// is the proof (same idiom as `replace_tracked_reusing_hits`' pins in
/// `damage::primitives::tests`): after production the snapshot's
/// buffers ARE the recording context's buffers, and the shell's spent
/// buffers went back to the context for the next frame — so the
/// returned snapshot cannot still point at the shell's allocation.
#[test]
fn c017_reusing_snapshot_takes_the_recording_buffers_by_identity() {
    use crate::composites::RepaintBoundary;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            RectView::filled(Color::RED).size(80.0, 20.0),
            RepaintBoundary::new(RectView::filled(Color::GREEN).size(80.0, 20.0)),
            RectView::filled(Color::BLUE).size(80.0, 20.0),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let _ = container.render_owned_snapshot(); // warm the boundary cache

    let shell = container.render_owned_snapshot();
    let shell_primitives_ptr = shell.primitives.as_ptr();

    // Probe the recording context's buffer addresses. The scene is
    // static and warmed, so the re-record inside the reusing call below
    // refills the same allocations (no growth, no shrink window).
    let (recording_primitives_ptr, recording_ids_ptr, recording_slices_ptr) = {
        let recorded = container.render_recorded();
        (
            recorded.primitives().as_ptr(),
            recorded.ids().as_ptr(),
            recorded.boundary_slices().as_ptr(),
        )
    };

    let snapshot = container.render_owned_snapshot_reusing(Some(shell));
    assert_eq!(
        snapshot.primitives.as_ptr(),
        recording_primitives_ptr,
        "the snapshot's primitive buffer must BE the recording buffer \
         (moved, not copied; audit C-017)"
    );
    assert_eq!(
        snapshot.primitive_ids.as_ptr(),
        recording_ids_ptr,
        "the snapshot's id buffer must BE the recording buffer (audit C-017)"
    );
    assert_eq!(
        snapshot.boundary_slices.as_ptr(),
        recording_slices_ptr,
        "the snapshot's slice buffer must BE the recording buffer (audit C-017)"
    );
    assert_ne!(
        snapshot.primitives.as_ptr(),
        shell_primitives_ptr,
        "the shell's spent allocation must have gone back to the \
         recording context, not been refilled in place"
    );
}

/// Audit C-017: for a clip-bearing scene the old `extend_from_slice`
/// copy deep-cloned every `Primitive::Group` (fresh children Vec per
/// clipped subtree per frame). The move-based reuse must extract the
/// snapshot with ZERO allocations beyond the recording pass itself —
/// pinned as: the reusing extraction allocates no more than a bare
/// `render_recorded` of the same static scene.
#[test]
fn c017_reusing_snapshot_does_not_clone_clipped_group_children() {
    use crate::alloc_counter::AllocSnapshot;

    let (handle, tx) = test_runtime_and_channel();
    // ScrollView clips its content: the recording wraps the rows into
    // `Primitive::Group`s via `pop_clip`, which is exactly the shape
    // whose children Vecs the old snapshot copy re-allocated per frame.
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(ScrollView::new(VStack::new((
            RectView::filled(Color::RED).size(80.0, 40.0),
            RectView::filled(Color::GREEN).size(80.0, 40.0),
            RectView::filled(Color::BLUE).size(80.0, 40.0),
        ))))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    // Warm: buffer capacities, clip scratch pool, boundary caches.
    let _ = container.render_owned_snapshot();
    let shell = container.render_owned_snapshot();
    assert!(
        shell
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Group(_))),
        "precondition: the clipped scene must record Group primitives"
    );

    // Baseline: one bare recording pass of the steady-state scene.
    let before_record = AllocSnapshot::current_thread();
    let _ = container.render_recorded();
    let record_allocs = AllocSnapshot::current_thread()
        .delta_since(before_record)
        .allocs;

    // The reusing extraction runs the same recording pass plus the
    // snapshot handoff; the handoff itself must not allocate.
    let before_reuse = AllocSnapshot::current_thread();
    let _snapshot = container.render_owned_snapshot_reusing(Some(shell));
    let reuse_allocs = AllocSnapshot::current_thread()
        .delta_since(before_reuse)
        .allocs;
    assert!(
        reuse_allocs <= record_allocs,
        "moving the recorded stream into the shell must not allocate: \
         recording alone {record_allocs} allocs, reusing extraction \
         {reuse_allocs} allocs (audit C-017 — the difference is the old \
         per-group children clone)"
    );
}
