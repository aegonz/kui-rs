//! Assistive-technology action routing: SetValue into text fields (audit
//! C-029), Increment/Decrement/numeric-SetValue on sliders + steppers and
//! scroll actions on scroll views (audit C-030), and virtual-child action
//! routing for menu items (audit C-041).
//!
//! Every test synthesizes the exact `ActionRequest` a platform adapter
//! emits (macOS `setAccessibilityValue:` / `accessibilityPerformIncrement`,
//! UIA RangeValue / ValuePattern, AT-SPI) and asserts on element state and
//! change callbacks — AT actions must flow through the same mutation paths
//! as pointer/keyboard input, never a forked one.

use super::*;
use crate::accessibility::{AccessibilityAction, AccessibilityActionRequest, AccessibilityRole};
use crate::component::Accessible;
use crate::composites::{
    Link, MenuItem, MenuView, ScrollViewElement, Slider, SliderRange, Stepper,
};
use accesskit::ActionData;

fn mounted(view_factory: ViewFactory, size: Size) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(size);
    container.rebuild();
    container.layout();
    container
}

fn node_id_with_role(update: &TreeUpdate, role: accesskit::Role) -> accesskit::NodeId {
    update
        .nodes
        .iter()
        .find_map(|(id, node)| (node.role() == role).then_some(*id))
        .unwrap_or_else(|| panic!("no node with role {role:?} in the accessibility tree"))
}

fn action_request(
    action: Action,
    target_node: accesskit::NodeId,
    data: Option<ActionData>,
) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node,
        data,
    }
}

fn first_scroll_offset(container: &ViewContainer) -> crate::composites::ScrollOffset {
    fn find(node: &dyn crate::component::AnyElement) -> Option<crate::composites::ScrollOffset> {
        if let Some(scroll_view) = node.as_any().downcast_ref::<ScrollViewElement>() {
            return Some(scroll_view.scroll_offset());
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }
    container
        .reconciler
        .root()
        .and_then(find)
        .expect("tree should contain a scroll view")
}

#[derive(Clone)]
struct ProjectedAccessibilityIdView {
    projected_id: ElementId,
    actions: Arc<AtomicUsize>,
}

struct ProjectedAccessibilityIdElement {
    backing_id: ElementId,
    projected_id: ElementId,
    actions: Arc<AtomicUsize>,
}

impl View for ProjectedAccessibilityIdView {
    type Element = ProjectedAccessibilityIdElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ProjectedAccessibilityIdElement {
            backing_id: ElementId::new(),
            projected_id: self.projected_id,
            actions: Arc::clone(&self.actions),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.projected_id = self.projected_id;
        element.actions = Arc::clone(&self.actions);
        false
    }
}

impl Element for ProjectedAccessibilityIdElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.backing_id
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }
}

impl Accessible for ProjectedAccessibilityIdElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(AccessibilityRole::ScrollView)
                .element_id(self.projected_id)
                .action(AccessibilityAction::ScrollDown),
        )
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        if !matches!(request, AccessibilityActionRequest::ScrollDown) {
            return EventOutcome::ignored();
        }
        self.actions.fetch_add(1, Ordering::SeqCst);
        EventOutcome::handled()
    }
}

#[test]
fn explicit_accessibility_node_id_routes_to_its_backing_element() {
    let projected_id = ElementId::new();
    let actions = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let actions = Arc::clone(&actions);
        move || {
            Box::new(ProjectedAccessibilityIdView {
                projected_id,
                actions: Arc::clone(&actions),
            })
        }
    });
    let mut container = mounted(view_factory, Size::new(80.0, 80.0));
    let update = container.accessibility_tree_update();
    let target = node_id_with_role(&update, accesskit::Role::ScrollView);
    assert_eq!(
        target,
        crate::accessibility::node_id_for_element(projected_id)
    );

    let outcome =
        container.handle_accessibility_action(&action_request(Action::ScrollDown, target, None));

    assert!(outcome.is_handled());
    assert_eq!(actions.load(Ordering::SeqCst), 1);
}

/// audit C-029: every platform adapter speaks `Action::SetValue` for text
/// inputs (macOS `setAccessibilityValue:`, UIA ValuePattern, AT-SPI) — the
/// request must replace the field's whole value through the same pipeline
/// as typing: binding write + `on_change`.
#[test]
fn at_set_value_replaces_a_text_fields_value_through_its_change_pipeline() {
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let changes: Arc<parking_lot::Mutex<Vec<String>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    let view_factory: ViewFactory = Box::new({
        let value_slot = Arc::clone(&value_slot);
        let changes = Arc::clone(&changes);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || "old".to_string());
                    *value_slot.lock() = Some(value.clone());
                    let changes = Arc::clone(&changes);
                    Box::new(TextField::new(value).on_change(move |text: &str| {
                        changes.lock().push(text.to_string());
                    }))
                })
            }))
        }
    });
    let mut container = mounted(view_factory, Size::new(320.0, 80.0));

    let update = container.accessibility_tree_update();
    let field = node_id_with_role(&update, accesskit::Role::TextInput);

    let result = container.handle_accessibility_action(&action_request(
        Action::SetValue,
        field,
        Some(ActionData::Value("hello world".into())),
    ));

    assert!(
        result.is_handled(),
        "Action::SetValue on a TextField must be handled (audit C-029)",
    );
    assert_eq!(
        value_slot.lock().as_ref().unwrap().unwrap_get(),
        "hello world",
        "the field's binding must carry the AT-provided value",
    );
    assert_eq!(
        changes.lock().as_slice(),
        ["hello world".to_string()],
        "on_change must fire exactly once, like a user edit",
    );
}

/// `Action::SetValue` dispatched directly to a field inside an active
/// declarative modal is a semantic edit, not a route dismissal. The modal
/// provider must survive the edit-triggered rebuild, and its field must stay
/// represented exactly once in the platform-consumer tree.
#[test]
fn at_set_value_inside_active_modal_preserves_the_modal_route() {
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let changes = Arc::new(AtomicUsize::new(0));
    let dismissals = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let value_slot = Arc::clone(&value_slot);
        let changes = Arc::clone(&changes);
        let dismissals = Arc::clone(&dismissals);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let value = ctx.state(0, || "old".to_string());
                *value_slot.lock() = Some(value.clone());
                let value_for_modal = value.clone();
                let changes_for_modal = Arc::clone(&changes);
                let dismissals = Arc::clone(&dismissals);

                Empty
                    .with_modal(true, move || {
                        let changes = Arc::clone(&changes_for_modal);
                        TextField::new(value_for_modal.clone()).on_change(move |_| {
                            changes.fetch_add(1, Ordering::SeqCst);
                        })
                    })
                    .on_dismiss(move || {
                        dismissals.fetch_add(1, Ordering::SeqCst);
                    })
            }))
        }
    });
    let mut container = mounted(view_factory, Size::new(640.0, 480.0));

    let update = container.accessibility_tree_update();
    let fields: Vec<_> = update
        .nodes
        .iter()
        .filter_map(|(id, node)| (node.role() == accesskit::Role::TextInput).then_some(*id))
        .collect();
    assert_eq!(fields.len(), 1, "active modal must expose one text field");

    let outcome = container.handle_accessibility_action(&action_request(
        Action::SetValue,
        fields[0],
        Some(ActionData::Value("updated by AT".into())),
    ));

    assert!(outcome.is_handled(), "modal TextField must handle SetValue");
    assert_eq!(
        value_slot.lock().as_ref().unwrap().unwrap_get(),
        "updated by AT",
    );
    assert_eq!(
        changes.load(Ordering::SeqCst),
        1,
        "the binding change pipeline must run exactly once",
    );
    assert_eq!(
        dismissals.load(Ordering::SeqCst),
        0,
        "SetValue must not request modal dismissal",
    );

    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("overlay layer");
    assert_eq!(layer.len(), 1, "the declarative modal must stay mounted");
    assert!(!layer.entries()[0].exiting, "the modal must not be exiting");
    assert_eq!(dismissals.load(Ordering::SeqCst), 0);

    let update = container.accessibility_tree_update();
    assert_eq!(
        update
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == accesskit::Role::TextInput)
            .count(),
        1,
        "the surviving modal field must be projected exactly once",
    );
    let _consumer_tree = accesskit_consumer::Tree::new(update, true);
}

/// audit C-029: AT value-setting is user input, so it must run the field's
/// format hooks — a value rejected by the input filter leaves the binding
/// untouched and reports `ignored`.
#[test]
fn at_set_value_respects_the_text_fields_input_filter() {
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let value_slot = Arc::clone(&value_slot);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || "42".to_string());
                    *value_slot.lock() = Some(value.clone());
                    Box::new(TextField::new(value).numeric())
                })
            }))
        }
    });
    let mut container = mounted(view_factory, Size::new(320.0, 80.0));

    let update = container.accessibility_tree_update();
    let field = node_id_with_role(&update, accesskit::Role::TextInput);

    let result = container.handle_accessibility_action(&action_request(
        Action::SetValue,
        field,
        Some(ActionData::Value("not a number".into())),
    ));

    assert!(
        !result.is_handled(),
        "a filter-rejected value must not be claimed as handled",
    );
    assert_eq!(
        value_slot.lock().as_ref().unwrap().unwrap_get(),
        "42",
        "a filter-rejected AT value must leave the binding untouched",
    );
}

/// audit C-029: the field's caret/selection must be published through
/// AccessKit's text model — a `TextRun` child carrying per-character
/// lengths, referenced by the input node's `text_selection`. Without it
/// macOS reports the field as not settable (`supports_text_ranges()` is
/// consulted before `setAccessibilityValue:`) and no AT can read by
/// character or track the caret.
#[test]
fn text_field_exposes_caret_and_selection_through_a_text_run() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "hello".to_string());
                Box::new(TextField::new(value))
            })
        }))
    });
    let mut container = mounted(view_factory, Size::new(320.0, 80.0));

    // Click far right of the text so the caret lands at the end (index 5).
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 300.0,
        y: 20.0,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 300.0,
        y: 20.0,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    let update = container.accessibility_tree_update();
    let (field_id, field_node) = update
        .nodes
        .iter()
        .find(|(_, node)| node.role() == accesskit::Role::TextInput)
        .expect("text field node");

    let run_id = *field_node
        .children()
        .iter()
        .find(|child| {
            update
                .nodes
                .iter()
                .any(|(id, node)| id == *child && node.role() == accesskit::Role::TextRun)
        })
        .unwrap_or_else(|| panic!("TextInput {field_id:?} must own a TextRun child (audit C-029)"));

    let (_, run_node) = update
        .nodes
        .iter()
        .find(|(id, _)| *id == run_id)
        .expect("run node present");
    assert_eq!(run_node.value(), Some("hello"));
    assert_eq!(
        run_node.character_lengths(),
        [1u8; 5],
        "per-character UTF-8 lengths for 'hello'",
    );

    let selection = field_node
        .text_selection()
        .expect("caret must be published as a collapsed text selection");
    assert_eq!(selection.focus.node, run_id);
    assert_eq!(
        selection.focus.character_index, 5,
        "caret sits after 'hello'"
    );
    assert_eq!(selection.anchor.node, run_id);
    assert_eq!(
        selection.anchor.character_index, 5,
        "no selection → collapsed"
    );
}

/// audit C-030: VoiceOver's adjust gesture arrives as
/// `Action::Increment` / `Action::Decrement`. A slider must move by its
/// step (keyboard step for continuous sliders), clamp at the range edges,
/// and fire `on_change` exactly like arrow keys and drags do.
#[test]
fn at_increment_and_decrement_adjust_a_slider_by_its_step() {
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<f32>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let changes = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let value_slot = Arc::clone(&value_slot);
        let changes = Arc::clone(&changes);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || 50.0_f32);
                    *value_slot.lock() = Some(value.clone());
                    let changes = Arc::clone(&changes);
                    Box::new(
                        Slider::new(value)
                            .range(SliderRange::stepped(0.0, 100.0, 5.0))
                            .on_change(move |_| {
                                changes.fetch_add(1, Ordering::SeqCst);
                            }),
                    )
                })
            }))
        }
    });
    let mut container = mounted(view_factory, Size::new(320.0, 60.0));

    let update = container.accessibility_tree_update();
    let slider = node_id_with_role(&update, accesskit::Role::Slider);

    let result =
        container.handle_accessibility_action(&action_request(Action::Increment, slider, None));
    assert!(
        result.is_handled(),
        "Action::Increment on a slider must be handled (audit C-030)",
    );
    assert_eq!(value_slot.lock().as_ref().unwrap().unwrap_get(), 55.0);

    container.handle_accessibility_action(&action_request(Action::Decrement, slider, None));
    container.handle_accessibility_action(&action_request(Action::Decrement, slider, None));
    assert_eq!(value_slot.lock().as_ref().unwrap().unwrap_get(), 45.0);
    assert_eq!(
        changes.load(Ordering::SeqCst),
        3,
        "each adjust fires on_change"
    );
}

/// audit C-030: UIA RangeValue.SetValue arrives as `Action::SetValue` with
/// a NUMERIC payload. It must clamp to the range and snap to the step —
/// the same quantization as every other mutation path.
#[test]
fn at_numeric_set_value_sets_a_slider_clamped_and_quantized() {
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<f32>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let value_slot = Arc::clone(&value_slot);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || 50.0_f32);
                    *value_slot.lock() = Some(value.clone());
                    Box::new(Slider::new(value).range(SliderRange::stepped(0.0, 100.0, 5.0)))
                })
            }))
        }
    });
    let mut container = mounted(view_factory, Size::new(320.0, 60.0));

    let update = container.accessibility_tree_update();
    let slider = node_id_with_role(&update, accesskit::Role::Slider);

    let result = container.handle_accessibility_action(&action_request(
        Action::SetValue,
        slider,
        Some(ActionData::NumericValue(52.4)),
    ));
    assert!(result.is_handled(), "numeric SetValue must be handled");
    assert_eq!(
        value_slot.lock().as_ref().unwrap().unwrap_get(),
        50.0,
        "52.4 snaps to the 5.0 step",
    );

    container.handle_accessibility_action(&action_request(
        Action::SetValue,
        slider,
        Some(ActionData::NumericValue(1000.0)),
    ));
    assert_eq!(
        value_slot.lock().as_ref().unwrap().unwrap_get(),
        100.0,
        "out-of-range values clamp to max",
    );
}

/// audit C-030: steppers expose the same numeric surface as sliders and
/// must honor the same AT adjust vocabulary.
#[test]
fn at_increment_and_decrement_adjust_a_stepper() {
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<f32>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let changes = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let value_slot = Arc::clone(&value_slot);
        let changes = Arc::clone(&changes);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, || 3.0_f32);
                    *value_slot.lock() = Some(value.clone());
                    let changes = Arc::clone(&changes);
                    Box::new(
                        Stepper::new(value, SliderRange::stepped(0.0, 5.0, 1.0)).on_change(
                            move |_| {
                                changes.fetch_add(1, Ordering::SeqCst);
                            },
                        ),
                    )
                })
            }))
        }
    });
    let mut container = mounted(view_factory, Size::new(320.0, 60.0));

    let update = container.accessibility_tree_update();
    let stepper = node_id_with_role(&update, accesskit::Role::Slider);

    let result =
        container.handle_accessibility_action(&action_request(Action::Increment, stepper, None));
    assert!(
        result.is_handled(),
        "Action::Increment on a stepper must be handled (audit C-030)",
    );
    assert_eq!(value_slot.lock().as_ref().unwrap().unwrap_get(), 4.0);

    // Clamp at max: two more increments stop at 5.0.
    container.handle_accessibility_action(&action_request(Action::Increment, stepper, None));
    container.handle_accessibility_action(&action_request(Action::Increment, stepper, None));
    assert_eq!(value_slot.lock().as_ref().unwrap().unwrap_get(), 5.0);

    container.handle_accessibility_action(&action_request(Action::Decrement, stepper, None));
    assert_eq!(value_slot.lock().as_ref().unwrap().unwrap_get(), 4.0);
    assert!(changes.load(Ordering::SeqCst) >= 3);
}

/// audit C-030: AT scroll actions must move a scroll view through the same
/// clamped offset pipeline as wheel input, and the scroll view must
/// advertise itself with a `ScrollView` role so adapters offer scrolling.
#[test]
fn at_scroll_actions_page_a_scroll_view() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            crate::composites::ScrollView::vertical(RectView::new().size(120.0, 600.0))
                .frame_size(120.0, 120.0),
        )
    });
    let mut container = mounted(view_factory, Size::new(120.0, 120.0));

    let update = container.accessibility_tree_update();
    let scroll = node_id_with_role(&update, accesskit::Role::ScrollView);

    let result =
        container.handle_accessibility_action(&action_request(Action::ScrollDown, scroll, None));
    assert!(
        result.is_handled(),
        "ScrollDown must be handled (audit C-030)"
    );
    let after_down = first_scroll_offset(&container);
    assert!(after_down.y > 0.0, "ScrollDown moves the viewport down");

    container.handle_accessibility_action(&action_request(
        Action::SetScrollOffset,
        scroll,
        Some(ActionData::SetScrollOffset(accesskit::Point::new(
            0.0, 50.0,
        ))),
    ));
    assert_eq!(first_scroll_offset(&container).y, 50.0);

    container.handle_accessibility_action(&action_request(Action::ScrollUp, scroll, None));
    let after_up = first_scroll_offset(&container);
    assert!(after_up.y < 50.0, "ScrollUp moves the viewport back up");

    // Clamped at the top: another ScrollUp cannot go negative.
    container.handle_accessibility_action(&action_request(Action::ScrollUp, scroll, None));
    assert!(first_scroll_offset(&container).y >= 0.0);
}

/// audit C-041: menu rows are virtual accessibility children — synthesized
/// nodes without backing elements. An `Action::Click` on a row's node id
/// must route to the OWNING `MenuViewElement` and activate that row's
/// callback, exactly like a pointer click or Enter. The separator between
/// the two actions pins the virtual-index → row-index mapping.
#[test]
fn at_click_on_a_menu_items_virtual_node_activates_the_row() {
    let selected: Arc<parking_lot::Mutex<Vec<String>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    let view_factory: ViewFactory = Box::new({
        let selected = Arc::clone(&selected);
        move || {
            let selected = Arc::clone(&selected);
            Box::new(
                MenuView::new(vec![
                    MenuItem::new("alpha", "Alpha"),
                    MenuItem::separator(),
                    MenuItem::new("beta", "Beta"),
                ])
                .on_select(move |id| {
                    selected.lock().push(id.to_string());
                }),
            )
        }
    });
    let mut container = mounted(view_factory, Size::new(240.0, 200.0));

    let update = container.accessibility_tree_update();
    let beta = update
        .nodes
        .iter()
        .find_map(|(id, node)| {
            (node.role() == accesskit::Role::MenuItem && node.label() == Some("Beta"))
                .then_some(*id)
        })
        .expect("menu item 'Beta' must be in the accessibility tree");

    let result = container.handle_accessibility_action(&action_request(Action::Click, beta, None));

    assert!(
        result.is_handled(),
        "Click on a virtual menu-item node must route to the owning menu (audit C-041)",
    );
    assert_eq!(
        selected.lock().as_slice(),
        ["beta".to_string()],
        "the clicked row's callback must fire with its id",
    );
}

/// audit C-041 guard: a Click on a DISABLED virtual row must not activate —
/// pointer hit-testing and keyboard navigation both skip disabled rows, so
/// the AT path must too.
#[test]
fn at_click_on_a_disabled_menu_item_is_ignored() {
    let selected: Arc<parking_lot::Mutex<Vec<String>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    let view_factory: ViewFactory = Box::new({
        let selected = Arc::clone(&selected);
        move || {
            let selected = Arc::clone(&selected);
            Box::new(
                MenuView::new(vec![
                    MenuItem::new("alpha", "Alpha"),
                    MenuItem::new("beta", "Beta").enabled(false),
                ])
                .on_select(move |id| {
                    selected.lock().push(id.to_string());
                }),
            )
        }
    });
    let mut container = mounted(view_factory, Size::new(240.0, 200.0));

    let update = container.accessibility_tree_update();
    let beta = update
        .nodes
        .iter()
        .find_map(|(id, node)| {
            (node.role() == accesskit::Role::MenuItem && node.label() == Some("Beta"))
                .then_some(*id)
        })
        .expect("disabled menu item still perceivable");

    let result = container.handle_accessibility_action(&action_request(Action::Click, beta, None));

    assert!(!result.is_handled());
    assert!(
        selected.lock().is_empty(),
        "a disabled row must not activate"
    );
}

/// audit C-039 follow-on sweep (flagged for this batch): `Link` carries an
/// explicit accessible name AND a visual `TextView` child with the same
/// string — the child must be pruned from the a11y projection so the label
/// is announced exactly once.
#[test]
fn link_label_is_announced_exactly_once() {
    let view_factory: ViewFactory = Box::new(|| Box::new(Link::new("Documentation")));
    let container = mounted(view_factory, Size::new(240.0, 60.0));

    let update = container.accessibility_tree_update();
    let labels = update
        .nodes
        .iter()
        .filter(|(_, node)| node.label() == Some("Documentation"))
        .count();
    assert_eq!(
        labels,
        1,
        "a named Link must not double-announce its visual text child; got: {:?}",
        update
            .nodes
            .iter()
            .map(|(id, n)| (id, n.role(), n.label().map(str::to_string)))
            .collect::<Vec<_>>(),
    );
}
