//! Accessibility tree integration: announcements, semantic boundaries, click routing.

use super::*;

/// The synthetic overlay host is a runtime ownership detail, not a second
/// accessibility route. User content is projected through the host's user
/// slot, while each laid-out overlay is projected exactly once through the
/// explicit overlay-entry pass (which supplies its window-space bounds and
/// stable overlay salt).
#[test]
fn active_modal_and_underlay_form_one_valid_accessibility_tree() {
    use std::collections::HashSet;

    const UNDERLAY: &str = "Underlay action";
    const MODAL: &str = "Modal action";

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(|| Box::new(Button::text(UNDERLAY).with_modal(true, || Button::text(MODAL))));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    let label_count = |label: &str| {
        update
            .nodes
            .iter()
            .filter(|(_, node)| {
                node.role() == accesskit::Role::Button && node.label() == Some(label)
            })
            .count()
    };
    assert_eq!(label_count(UNDERLAY), 1, "underlay must be emitted once");
    assert_eq!(label_count(MODAL), 1, "modal must be emitted once");

    let mut node_ids = HashSet::new();
    let mut referenced_children = HashSet::new();
    for (id, node) in &update.nodes {
        assert!(
            node_ids.insert(*id),
            "duplicate accessibility node id: {id:?}"
        );

        let mut local_children = HashSet::new();
        for child in node.children() {
            assert!(
                local_children.insert(*child),
                "node {id:?} references child {child:?} more than once",
            );
            assert!(
                referenced_children.insert(*child),
                "accessibility child {child:?} has more than one parent",
            );
        }
    }

    // This is the same structural validation performed by the platform
    // adapters before exposing the tree to VoiceOver/UIA/AT-SPI.
    let _consumer_tree = accesskit_consumer::Tree::new(update, true);
}

/// KUI lays out in logical points, while AccessKit's platform adapters consume
/// final tree coordinates in physical pixels. The root transform is the one
/// authoritative logical-to-physical conversion for every user and overlay
/// node in the window.
#[test]
fn accessibility_root_scales_logical_bounds_to_physical_pixels() {
    const SCALE: f64 = 2.0;

    let (handle, tx) = test_runtime_and_channel();
    let mut environment = Environment::new();
    crate::responsive::install_root_metrics(&mut environment, Size::ZERO, SCALE as f32);
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::text("Retina target")
                .frame_size(120.0, 40.0)
                .padding(12.0),
        )
    });
    let mut container = ViewContainer::with_environment(view_factory, environment, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    let raw_button_bounds = update
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.role() == accesskit::Role::Button)
                .then(|| node.bounds())
                .flatten()
        })
        .expect("button must publish logical bounds");

    let consumer = accesskit_consumer::Tree::new(update, true);
    let root = consumer.state().root();
    let expected_transform = accesskit::Affine::scale(SCALE);
    assert_eq!(
        root.direct_transform(),
        expected_transform,
        "the AccessKit root must convert KUI logical points to physical pixels",
    );

    let button = root.children().next().expect("button root child");
    assert_eq!(button.role(), accesskit::Role::Button);
    assert_eq!(button.transform(), expected_transform);
    let physical_bounds = button.bounding_box().expect("transformed button bounds");
    assert_eq!(physical_bounds.width(), raw_button_bounds.width() * SCALE);
    assert_eq!(physical_bounds.height(), raw_button_bounds.height() * SCALE);
}

/// Fractional display scales must preserve the same one-parent tree contract
/// when more than one overlay provider is active. This covers the common
/// Windows 125%/150% case in addition to integer Retina scaling.
#[test]
fn fractional_scale_multiple_overlays_form_one_valid_accessibility_tree() {
    use std::collections::HashSet;

    const SCALE: f32 = 1.5;
    const UNDERLAY: &str = "Fractional underlay";
    const LOWER: &str = "Lower overlay";
    const UPPER: &str = "Upper overlay";

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(crate::ZStack::new((
            Button::text(UNDERLAY),
            Empty.with_modal(true, || Button::text(LOWER)),
            Empty.with_modal(true, || Button::text(UPPER)),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.update_viewport_geometry(Size::new(320.0, 200.0), SCALE);
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    for label in [UNDERLAY, LOWER, UPPER] {
        assert_eq!(
            update
                .nodes
                .iter()
                .filter(|(_, node)| {
                    node.role() == accesskit::Role::Button && node.label() == Some(label)
                })
                .count(),
            1,
            "{label} must be emitted exactly once",
        );
    }

    let mut node_ids = HashSet::new();
    let mut referenced_children = HashSet::new();
    for (id, node) in &update.nodes {
        assert!(node_ids.insert(*id), "duplicate node id: {id:?}");
        for child in node.children() {
            assert!(
                referenced_children.insert(*child),
                "accessibility child {child:?} has more than one parent",
            );
        }
    }

    let consumer = accesskit_consumer::Tree::new(update, true);
    assert_eq!(
        consumer.state().root().direct_transform(),
        accesskit::Affine::scale(f64::from(SCALE)),
    );
}

/// A native window can move between monitors without changing its logical
/// size. Applying that geometry must still update the container's root
/// metrics and the next accessibility tree's physical-pixel transform.
#[test]
fn viewport_scale_change_refreshes_the_accessibility_root_transform() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Scale target")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let logical_size = Size::new(320.0, 200.0);
    container.resize(logical_size);
    container.rebuild();
    container.layout();

    container.update_viewport_geometry(logical_size, 2.0);

    assert_eq!(
        container
            .environment()
            .get::<crate::responsive::ViewportMetrics>()
            .expect("root viewport metrics")
            .scale_factor,
        2.0,
    );
    assert_eq!(
        container.pending_full_tree_reconcile_reason(),
        Some(FullTreeReconcileReason::Environment),
        "a scale change must invalidate environment-dependent descriptions",
    );
    container.rebuild();
    container.layout();

    let consumer = accesskit_consumer::Tree::new(container.accessibility_tree_update(), true);
    assert_eq!(
        consumer.state().root().direct_transform(),
        accesskit::Affine::scale(2.0),
    );
}

#[test]
fn announcements_appear_as_live_region_virtual_nodes() {
    use crate::accessibility::AnnouncementPriority;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));
    container.rebuild();
    container.layout();

    container
        .announcer()
        .announce("Saved successfully", AnnouncementPriority::Polite);
    container
        .announcer()
        .announce("Network error", AnnouncementPriority::Assertive);

    let update = container.accessibility_tree_update();
    let live_nodes: Vec<_> = update
        .nodes
        .iter()
        .filter(|(_, node)| {
            matches!(
                node.live(),
                Some(accesskit::Live::Polite | accesskit::Live::Assertive)
            )
        })
        .collect();
    assert_eq!(live_nodes.len(), 2);
    assert!(
        live_nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Saved successfully")
                && n.live() == Some(accesskit::Live::Polite))
    );
    assert!(
        live_nodes
            .iter()
            .any(|(_, n)| n.label() == Some("Network error")
                && n.live() == Some(accesskit::Live::Assertive))
    );

    // Subsequent build call drains the queue.
    let next = container.accessibility_tree_update();
    assert!(next.nodes.iter().all(|(_, node)| !matches!(
        node.live(),
        Some(accesskit::Live::Polite | accesskit::Live::Assertive)
    )));
}

/// Static text must be visible to screen readers (audit C-039): a plain
/// `TextView` emits a `Role::Label` node carrying its content, with bounds
/// filled in from layout.
#[test]
fn static_text_view_appears_in_accessibility_tree() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(TextView::new("hello world")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 60.0));
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    assert!(
        update.nodes.iter().any(|(_, node)| {
            node.role() == accesskit::Role::Label
                && node.label() == Some("hello world")
                && node.bounds().is_some()
        }),
        "TextView content must appear as a Label node in the a11y tree; got: {:?}",
        update
            .nodes
            .iter()
            .map(|(id, n)| (id, n.role(), n.label().map(str::to_string)))
            .collect::<Vec<_>>(),
    );
}

/// audit C-039: `ReactiveText` renders an Observable-backed string at paint
/// time — the a11y tree must carry the CURRENT formatted value, not silence.
#[test]
fn reactive_text_appears_in_accessibility_tree_with_current_value() {
    use crate::composites::reactive_text::reactive_text;
    use std::borrow::Cow;

    let (handle, tx) = test_runtime_and_channel();
    let obs = Observable::new(7_i32);
    let factory_obs = obs.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            reactive_text(factory_obs.clone(), |v: &i32| format!("v={v}"))
                .candidates(vec![Cow::Borrowed("v=99999")]),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 60.0));
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    assert!(
        update
            .nodes
            .iter()
            .any(|(_, node)| node.role() == accesskit::Role::Label && node.label() == Some("v=7")),
        "ReactiveText's current value must appear as a Label node; got: {:?}",
        update
            .nodes
            .iter()
            .map(|(id, n)| (id, n.role(), n.label().map(str::to_string)))
            .collect::<Vec<_>>(),
    );
}

/// audit C-039: `TruncatingText` visually ellipsizes, but assistive tech must
/// receive the FULL untruncated string — and exactly once (no duplicate node
/// from the wrapper + inner text pair).
#[test]
fn truncating_text_exposes_full_untruncated_text() {
    const FULL: &str = "The Quick Brown Fox Jumps Over The Lazy Dog Incorporated";

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(|| Box::new(crate::truncating_text_with_tooltip(FULL).frame_width(60.0)));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(80.0, 40.0));
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    let full_text_labels = update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == accesskit::Role::Label && node.label() == Some(FULL))
        .count();
    assert_eq!(
        full_text_labels,
        1,
        "the full untruncated text must appear exactly once as a Label node; got: {:?}",
        update
            .nodes
            .iter()
            .map(|(id, n)| (id, n.role(), n.label().map(str::to_string)))
            .collect::<Vec<_>>(),
    );
}

/// audit C-039 follow-on: with static text projecting automatically, a
/// labeled control whose visible text duplicates its accessible name must
/// not be announced twice. An explicitly named Disclosure prunes its header
/// text subtree (`accessibility_child_hidden`); an unnamed one keeps the
/// header text projected as its only label source.
#[test]
fn labeled_disclosure_does_not_double_announce_its_header_text() {
    use crate::composites::Disclosure;

    let count_labels = |factory: ViewFactory| {
        let (handle, tx) = test_runtime_and_channel();
        let mut container = ViewContainer::new(factory, handle, tx);
        container.resize(Size::new(240.0, 120.0));
        container.rebuild();
        container.layout();
        container
            .accessibility_tree_update()
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some("Market Data"))
            .count()
    };

    let named: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let expanded = ctx.state(0, || false);
                Box::new(
                    Disclosure::new(
                        expanded,
                        TextView::new("Market Data"),
                        TextView::new("Body"),
                    )
                    .name("Market Data"),
                )
            })
        }))
    });
    assert_eq!(
        count_labels(named),
        1,
        "an explicitly named disclosure must expose its label exactly once",
    );

    let unnamed: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let expanded = ctx.state(0, || false);
                Box::new(Disclosure::new(
                    expanded,
                    TextView::new("Market Data"),
                    TextView::new("Body"),
                ))
            })
        }))
    });
    assert_eq!(
        count_labels(unnamed),
        1,
        "an unnamed disclosure must keep its header text projected as the label source",
    );
}

/// audit C-040: the macOS adapter (accesskit_macos 0.27) generates
/// `NSAccessibilityAnnouncementRequestedNotification` only for live nodes
/// whose `NodeWrapper::label()` is `Some`, and speaks that text. For
/// `Role::Label` (kui's Text role) `label()` reads the node's `value()`, not
/// its name, so a name-only Label live node is silent.
/// Windows/AT-SPI key off the NAME instead, so both must be set. All
/// adapters additionally run the node through accesskit_consumer's
/// `common_filter`, which EXCLUDES `Role::GenericContainer` — a live region
/// with that role never produces an announcement event on any platform.
#[test]
fn announcement_nodes_satisfy_every_platform_adapters_trigger_contract() {
    use crate::accessibility::AnnouncementPriority;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));
    container.rebuild();
    container.layout();

    container
        .announcer()
        .announce("Saved successfully", AnnouncementPriority::Polite);

    let update = container.accessibility_tree_update();
    let (_, node) = update
        .nodes
        .iter()
        .find(|(_, node)| node.live() == Some(accesskit::Live::Polite))
        .expect("announcement must emit a live node");
    assert_eq!(
        node.value(),
        Some("Saved successfully"),
        "macOS announces node.value(); a name-only live node is silent",
    );
    assert_eq!(
        node.label(),
        Some("Saved successfully"),
        "Windows/AT-SPI announce off the name",
    );
    assert_ne!(
        node.role(),
        accesskit::Role::GenericContainer,
        "common_filter drops GenericContainer nodes before the adapters see them",
    );
}

/// audit C-040: adapters announce on `node_added` / value-changed
/// `node_updated`. Re-using one node id for a repeated identical text would
/// diff as a no-change update and be dropped — every drained announcement
/// must get a fresh node id.
#[test]
fn repeated_identical_announcements_get_fresh_node_ids() {
    use crate::accessibility::AnnouncementPriority;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));
    container.rebuild();
    container.layout();

    let live_id = |update: &TreeUpdate| {
        update
            .nodes
            .iter()
            .find(|(_, node)| node.live() == Some(accesskit::Live::Polite))
            .map(|(id, _)| *id)
            .expect("announcement must emit a live node")
    };

    container
        .announcer()
        .announce("Saved", AnnouncementPriority::Polite);
    let first = live_id(&container.accessibility_tree_update());
    container
        .announcer()
        .announce("Saved", AnnouncementPriority::Polite);
    let second = live_id(&container.accessibility_tree_update());

    assert_ne!(
        first, second,
        "a repeated identical announcement must arrive as node_added, not a no-change node_updated",
    );
}

/// audit C-042: kui permits Focusable-without-Accessible, so the focused
/// element may have emitted no a11y node. `TreeUpdate.focus` must then clamp
/// to the window root — accesskit_consumer's `validate_global` panics on a
/// focus id missing from the node list, crashing the app the moment a screen
/// reader attaches.
#[test]
fn dangling_focus_falls_back_to_the_root_node() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));
    container.rebuild();
    container.layout();

    // Focus an element id that no emitted node carries (the shape a bare
    // Focusable wrapper or a projection missing `.element_id` produces).
    container
        .interaction_state
        .set_focus(Some(crate::interaction::ElementId::new()));

    let update = container.accessibility_tree_update();
    assert!(
        update.nodes.iter().any(|(id, _)| *id == update.focus),
        "TreeUpdate.focus must always reference an emitted node",
    );
    assert_eq!(update.focus, ROOT_NODE_ID);
}

#[test]
fn test_accessibility_tree_contains_text_field_and_focus() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "hello".to_string());
                Box::new(TextField::new(value).placeholder("Email"))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 80.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    let update = container.accessibility_tree_update();
    assert_eq!(
        update.tree.as_ref().map(|tree| tree.root),
        Some(ROOT_NODE_ID)
    );
    assert_ne!(update.focus, ROOT_NODE_ID);
    assert!(update.nodes.iter().any(|(_, node)| {
        node.role() == accesskit::Role::TextInput
            && node.label() == Some("Email")
            && node.value() == Some("hello")
            && node.bounds().is_some()
    }));
}

#[test]
fn test_accessibility_click_invokes_focused_button_action() {
    let (handle, tx) = test_runtime_and_channel();
    let clicked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let clicked = clicked.clone();
        move || {
            let clicked = clicked.clone();
            Box::new(Button::text("Save").on_click(move || {
                clicked.fetch_add(1, Ordering::SeqCst);
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 80.0));
    container.rebuild();
    container.layout();

    let update = container.accessibility_tree_update();
    let button_node = update
        .nodes
        .iter()
        .find_map(|(id, node)| (node.role() == accesskit::Role::Button).then_some(*id))
        .expect("button should be in accessibility tree");

    let result = container.handle_accessibility_action(&ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: button_node,
        data: None,
    });

    assert_eq!(result, EventOutcome::handled());
    assert_eq!(clicked.load(Ordering::SeqCst), 1);
}

#[test]
fn button_semantic_boundary_routes_nested_visual_content_to_outer_button() {
    let (handle, tx) = test_runtime_and_channel();
    let outer_clicked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner_clicked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let outer_clicked = Arc::clone(&outer_clicked);
        let inner_clicked = Arc::clone(&inner_clicked);
        move || {
            let outer_clicked = Arc::clone(&outer_clicked);
            let inner_clicked = Arc::clone(&inner_clicked);
            Box::new(
                Button::new(HStack::new((
                    Button::text("Inner").on_click(move || {
                        inner_clicked.fetch_add(1, Ordering::SeqCst);
                    }),
                    TextView::new("Visual"),
                )))
                .accessibility_label("Outer")
                .on_click(move || {
                    outer_clicked.fetch_add(1, Ordering::SeqCst);
                }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 80.0));
    container.rebuild();
    container.layout();
    container.spatial_index = SpatialIndex::new();

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(outer_clicked.load(Ordering::SeqCst), 1);
    assert_eq!(inner_clicked.load(Ordering::SeqCst), 0);
}

#[test]
fn checkbox_label_text_click_routes_to_label_wrapper() {
    let (handle, tx) = test_runtime_and_channel();
    let checked: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let checked = Arc::clone(&checked);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let binding = ctx.state(0, || false);
                    *checked.lock() = Some(binding.clone());
                    Box::new(Checkbox::new(binding).with_label("Stay signed in"))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 48.0));
    container.rebuild();
    container.layout();
    container.spatial_index = SpatialIndex::new();

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 32.0,
        y: 8.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 32.0,
        y: 8.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        checked
            .lock()
            .as_ref()
            .expect("checkbox binding should be captured")
            .unwrap_get()
    );
}

#[test]
fn switch_label_text_click_routes_to_label_wrapper() {
    let (handle, tx) = test_runtime_and_channel();
    let is_on: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let is_on = Arc::clone(&is_on);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let binding = ctx.state(0, || false);
                    *is_on.lock() = Some(binding.clone());
                    Box::new(Switch::new(binding).with_label("Live updates"))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 56.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 64.0,
        y: 12.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 64.0,
        y: 12.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        is_on
            .lock()
            .as_ref()
            .expect("switch binding should be captured")
            .unwrap_get()
    );
}

#[test]
fn button_semantic_boundary_hides_visual_children_from_accessibility_tree() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            Button::new(HStack::new((
                Button::text("Inner"),
                TextView::new("Visual"),
            )))
            .accessibility_label("Outer"),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 80.0));
    container.rebuild();
    container.layout();

    let labels = container
        .accessibility_tree_update()
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == accesskit::Role::Button)
        .map(|(_, node)| node.label().map(str::to_string))
        .collect::<Vec<_>>();

    assert_eq!(labels, vec![Some("Outer".to_string())]);
}

/// Assistive tech identifies the toolkit through the tree's metadata. Since
/// accesskit_consumer 0.38 an absent `toolkit_name` reads as "AccessKit", so
/// the update's `TreeInfo` must keep naming kui and its version explicitly.
#[test]
fn accessibility_tree_reports_kui_toolkit_to_the_consumer() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Toolkit")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(120.0, 40.0));
    container.rebuild();
    container.layout();

    let consumer = accesskit_consumer::Tree::new(container.accessibility_tree_update(), true);
    assert_eq!(consumer.state().toolkit_name(), "kui");
    assert_eq!(
        consumer.state().toolkit_version(),
        Some(env!("CARGO_PKG_VERSION")),
    );
}
