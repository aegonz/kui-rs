//! FW1': accessibility by subtree, after publish. A budget that runs out
//! sends a partial update that AccessKit accepts, and later emits finish
//! the tree.

use std::time::Instant;

use kui_frame::SystemClock;

use super::*;
use crate::frame::WorkBudget;

const UNDERLAY: &str = "Underlay";
const LOWER: &str = "Lower";
const UPPER: &str = "Upper";

/// The user view and two modal overlays: three subtrees.
fn three_subtrees() -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(crate::ZStack::new((
            Button::text(UNDERLAY),
            Empty.with_modal(true, || Button::text(LOWER)),
            Empty.with_modal(true, || Button::text(UPPER)),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container
}

/// A budget whose deadline has passed: `remaining()` is zero.
fn spent() -> WorkBudget<'static> {
    WorkBudget::until(Instant::now(), &SystemClock)
}

/// The labels of the buttons among `update`'s nodes, sorted.
fn button_labels(update: &TreeUpdate) -> Vec<String> {
    let mut labels: Vec<String> = update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == accesskit::Role::Button)
        .filter_map(|(_, node)| node.label().map(str::to_owned))
        .collect();
    labels.sort_unstable();
    labels
}

/// The label of node `id` in `update`.
fn label_of(update: &TreeUpdate, id: NodeId) -> String {
    update
        .nodes
        .iter()
        .find(|(node_id, _)| *node_id == id)
        .and_then(|(_, node)| node.label())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("node {id:?} has no label in the update"))
}

/// The node of the button labelled `label` in `update`.
fn button_labelled(update: &TreeUpdate, label: &str) -> NodeId {
    update
        .nodes
        .iter()
        .find(|(_, node)| node.role() == accesskit::Role::Button && node.label() == Some(label))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("no button labelled {label}"))
}

/// The labels of the buttons AccessKit's tree holds, sorted.
fn held_labels(tree: &accesskit_consumer::Tree) -> Vec<String> {
    fn walk(node: &accesskit_consumer::NodeRef<'_>, labels: &mut Vec<String>) {
        if node.role() == accesskit::Role::Button
            && let Some(label) = node.label()
        {
            labels.push(label);
        }
        for child in node.children() {
            walk(&child, labels);
        }
    }
    let mut labels = Vec::new();
    walk(&tree.state().root(), &mut labels);
    labels.sort_unstable();
    labels
}

/// Ignores what changed: the tests read the tree.
struct Ignore;

impl accesskit_consumer::TreeChangeHandler for Ignore {
    fn node_added(&mut self, _node: &accesskit_consumer::NodeRef<'_>) {}

    fn node_updated(
        &mut self,
        _old: &accesskit_consumer::NodeRef<'_>,
        _new: &accesskit_consumer::NodeRef<'_>,
    ) {
    }

    fn focus_moved(
        &mut self,
        _old: Option<&accesskit_consumer::NodeRef<'_>>,
        _new: Option<&accesskit_consumer::NodeRef<'_>>,
    ) {
    }

    fn node_removed(&mut self, _node: &accesskit_consumer::NodeRef<'_>) {}
}

/// Apply `update` as a platform adapter does: `accesskit_consumer`
/// validates it and panics on an invalid one (a child it does not hold and
/// the update does not carry, a node with two parents, a dangling focus).
fn apply(tree: &mut accesskit_consumer::Tree, update: TreeUpdate) {
    tree.update_and_process_changes(update, &mut Ignore);
}

/// The first emit sends the whole tree. After a change, a spent budget
/// builds the oldest pending subtree (the user view) and the focused one,
/// lists the third by the root AccessKit holds, and AccessKit accepts it.
#[test]
fn a_spent_budget_sends_a_partial_update_that_accesskit_accepts() {
    let mut container = three_subtrees();
    container.rebuild();
    container.layout();
    let AccessibilityEmit { update, deferred } =
        container.accessibility_update(false, WorkBudget::unbounded());
    assert!(!deferred);
    let first = update.expect("the first emit sends the whole tree");
    assert_eq!(button_labels(&first), [LOWER, UNDERLAY, UPPER]);
    let mut tree = accesskit_consumer::Tree::new(first, true);

    let AccessibilityEmit { update, deferred } = container.accessibility_update(true, spent());
    assert!(deferred, "a spent budget leaves a subtree");
    assert!(container.accessibility_continuation_pending());
    let partial = update.expect("the oldest pending subtree is built");
    let built = button_labels(&partial);
    assert!(built.iter().any(|label| label == UNDERLAY), "{built:?}");
    assert!(built.len() < 3, "{built:?}");
    apply(&mut tree, partial);
    assert_eq!(held_labels(&tree), [LOWER, UNDERLAY, UPPER]);
}

/// An emit with nothing new continues the build: one subtree per spent
/// budget until none is left, each update counted. Then the gate skips.
#[test]
fn continuations_finish_the_tree_one_subtree_per_spent_budget() {
    let mut container = three_subtrees();
    container.rebuild();
    container.layout();
    let first = container
        .accessibility_update(false, WorkBudget::unbounded())
        .update
        .expect("the whole tree");
    let mut tree = accesskit_consumer::Tree::new(first, true);
    let builds = container.a11y_tree_build_invocations();
    let partial = container
        .accessibility_update(true, spent())
        .update
        .expect("a partial update");
    let mut left = 3 - button_labels(&partial).len();
    apply(&mut tree, partial);
    let mut continuations = 0_u64;
    while container.accessibility_continuation_pending() {
        let AccessibilityEmit { update, deferred } = container.accessibility_update(false, spent());
        let update = update.expect("a continuation builds a subtree");
        assert_eq!(
            button_labels(&update).len(),
            1,
            "one subtree per spent budget"
        );
        apply(&mut tree, update);
        continuations += 1;
        left -= 1;
        assert_eq!(deferred, left > 0);
        assert!(continuations <= 2, "at most two subtrees were left");
    }
    assert_eq!(left, 0);
    assert_eq!(held_labels(&tree), [LOWER, UNDERLAY, UPPER]);
    assert_eq!(
        container.a11y_tree_build_invocations() - builds,
        1 + continuations
    );
    let AccessibilityEmit { update, deferred } = container.accessibility_update(false, spent());
    assert!(
        update.is_none() && !deferred,
        "nothing changed and nothing is left"
    );
}

/// A subtree AccessKit never received is left out of a partial update
/// until it is built: listing its root would name a node AccessKit does
/// not hold. Overlay entries get bounds at their first layout, so an emit
/// before layout holds the user view only.
#[test]
fn a_subtree_accesskit_never_received_is_left_out_until_it_is_built() {
    let mut container = three_subtrees();
    container.rebuild();
    let first = container
        .accessibility_update(false, WorkBudget::unbounded())
        .update
        .expect("the first emit");
    assert_eq!(
        button_labels(&first),
        [UNDERLAY],
        "overlays have no bounds before layout"
    );
    let mut tree = accesskit_consumer::Tree::new(first, true);
    container.layout();
    let AccessibilityEmit { update, deferred } = container.accessibility_update(true, spent());
    assert!(deferred);
    let partial = update.expect("a partial update");
    let built = button_labels(&partial);
    assert!(built.len() < 3, "{built:?}");
    apply(&mut tree, partial);
    assert_eq!(
        held_labels(&tree),
        built,
        "AccessKit holds exactly what was sent"
    );
    for _ in 0..2 {
        let AccessibilityEmit { update, deferred } = container.accessibility_update(false, spent());
        if let Some(update) = update {
            apply(&mut tree, update);
        }
        if !deferred {
            break;
        }
    }
    assert!(!container.accessibility_continuation_pending());
    assert_eq!(held_labels(&tree), [LOWER, UNDERLAY, UPPER]);
}

/// Focus first: a spent budget still builds the subtree that holds focus,
/// and the update's focus names a node of that build.
#[test]
fn a_spent_budget_builds_the_focused_subtree_and_the_oldest_pending_one() {
    let mut container = three_subtrees();
    container.rebuild();
    container.layout();
    let first = container
        .accessibility_update(false, WorkBudget::unbounded())
        .update
        .expect("the whole tree");
    // A modal focuses its button when it shows; focus Upper's if none did.
    let focused = if first.focus == ROOT_NODE_ID {
        let upper = button_labelled(&first, UPPER);
        let outcome = container.handle_accessibility_action(&ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: upper,
            data: None,
        });
        assert!(outcome.is_handled(), "Upper's button takes focus");
        UPPER.to_owned()
    } else {
        label_of(&first, first.focus)
    };
    assert!(focused == LOWER || focused == UPPER, "{focused}");
    let mut tree = accesskit_consumer::Tree::new(first, true);
    let AccessibilityEmit { update, deferred } = container.accessibility_update(true, spent());
    assert!(deferred, "the other overlay is left");
    let partial = update.expect("a partial update");
    let mut expected = vec![UNDERLAY.to_owned(), focused.clone()];
    expected.sort_unstable();
    assert_eq!(button_labels(&partial), expected);
    assert_eq!(label_of(&partial, partial.focus), focused);
    apply(&mut tree, partial);
    assert_eq!(held_labels(&tree), [LOWER, UNDERLAY, UPPER]);
}

/// An unbounded budget (kui-test's pump, a query) builds every pending
/// subtree in one update, as before FW1'.
#[test]
fn an_unbounded_budget_builds_every_pending_subtree_in_one_update() {
    let mut container = three_subtrees();
    container.rebuild();
    container.layout();
    let first = container
        .accessibility_update(false, WorkBudget::unbounded())
        .update
        .expect("the whole tree");
    let mut tree = accesskit_consumer::Tree::new(first, true);
    let AccessibilityEmit { update, deferred } =
        container.accessibility_update(true, WorkBudget::unbounded());
    assert!(!deferred);
    let update = update.expect("an update");
    assert_eq!(button_labels(&update), [LOWER, UNDERLAY, UPPER]);
    apply(&mut tree, update);
    assert!(!container.accessibility_continuation_pending());
}

/// With no assistive technology listening, what is left is dropped; the
/// next activation sends one whole tree whatever the budget.
#[test]
fn an_inactive_adapter_drops_what_is_left_and_activation_sends_a_whole_tree() {
    let mut container = three_subtrees();
    let latch = Arc::new(AtomicBool::new(true));
    container.set_accessibility_activation(Arc::clone(&latch));
    container.rebuild();
    container.layout();
    let _ = container.accessibility_update(false, WorkBudget::unbounded());
    assert!(container.accessibility_update(true, spent()).deferred);
    latch.store(false, Ordering::Release);
    assert!(!container.accessibility_continuation_pending());
    let AccessibilityEmit { update, deferred } = container.accessibility_update(false, spent());
    assert!(update.is_none() && !deferred);
    assert!(
        container.a11y_pending.is_empty() && container.a11y_sent.is_empty(),
        "an inactive adapter holds nothing and is owed nothing"
    );
    latch.store(true, Ordering::Release);
    assert!(
        !container.accessibility_continuation_pending(),
        "the next adapter is owed a whole tree, not what the last one was"
    );
    let AccessibilityEmit { update, deferred } = container.accessibility_update(false, spent());
    assert!(!deferred);
    assert_eq!(
        button_labels(&update.expect("activation sends the whole tree")),
        [LOWER, UNDERLAY, UPPER]
    );
}

/// A subtree that is gone takes its action targets with it: the first
/// emit after an overlay closed keeps no target of that overlay, so the
/// table does not grow with each overlay a window shows and closes.
#[test]
fn a_closed_overlay_takes_its_action_targets_with_it() {
    let shown = Observable::new(true);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let shown = shown.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let is_shown = ctx.read(&shown);
                    Box::new(Button::text(UNDERLAY).with_modal(is_shown, || Button::text(UPPER)))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    let start = Instant::now();
    container.set_animation_time(start);
    let rebuilt = container.rebuild();
    container.layout();
    let first = container
        .accessibility_update(rebuilt, WorkBudget::unbounded())
        .update
        .expect("the whole tree");
    assert_eq!(button_labels(&first), [UNDERLAY, UPPER]);
    let overlay_targets = |container: &ViewContainer| {
        container
            .a11y_targets
            .lock()
            .values()
            .filter(|(key, _)| *key != A11ySubtree::UserView)
            .count()
    };
    assert!(overlay_targets(&container) > 0, "the modal's button routes");

    shown.set(false);
    // The modal's exit runs on the animation clock: its entry goes once
    // the exit has finished.
    for ms in [0, 1_000] {
        let at = start + Duration::from_millis(ms);
        container.set_animation_time(at);
        container.scheduler().clone().fire_at(at);
        container.rebuild();
        container.layout();
    }
    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "the modal has closed"
    );
    let update = container
        .accessibility_update(true, WorkBudget::unbounded())
        .update
        .expect("the change is sent");
    assert_eq!(button_labels(&update), [UNDERLAY]);
    assert_eq!(
        overlay_targets(&container),
        0,
        "the closed modal's targets are gone"
    );
}
