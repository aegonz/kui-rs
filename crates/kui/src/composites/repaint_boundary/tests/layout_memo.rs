use super::*;
use crate::animation::Transaction;
use crate::component::primitives::RectView;
use crate::component::{LayoutModifiers, RebuildOutcome, VisualModifiers};
use crate::environment::Environment;
use crate::layout::{EdgeInsets, LayoutOwner};
use crate::style::Color;
use crate::{CanvasView, HStack};

fn clear(element: &mut dyn crate::component::AnyElement) {
    if let Some(dirty) = element.dirty_flags_mut() {
        dirty.clear_all();
    }
    for child in element.children_mut() {
        clear(child.as_mut());
    }
}
fn layout(
    boundary: &mut RepaintBoundaryElement,
    constraints: BoxConstraints,
    insets: EdgeInsets,
) -> Size {
    let mut owner = LayoutOwner::new();
    let env = Environment::default();
    let tx = Transaction::default();
    let mut cx = LayoutCtx::new(
        &mut owner,
        &env,
        &tx,
        std::time::Instant::now(),
        None,
        None,
        None,
        insets,
    );
    boundary.layout(constraints, &mut cx)
}
fn capture(boundary: &mut RepaintBoundaryElement, size: Size) -> BoundaryCaptureId {
    clear(boundary);
    let mut ctx = RenderContext::new();
    boundary.render(&mut ctx, size);
    boundary.cache.borrow().capture_id.unwrap()
}
fn prove_body<V: View>(body: V, expected_size: Size) {
    let env = Environment::default();
    let mut ctx = BuildContext::new(&env);
    let view = body.repaint_boundary();
    let mut boundary = view.build(&mut ctx);
    let constraints = BoxConstraints::loose(Size::new(300.0, 100.0));
    assert_eq!(
        layout(&mut boundary, constraints, EdgeInsets::ZERO),
        expected_size
    );
    let first = capture(&mut boundary, Size::new(300.0, 100.0));
    Reconciler::mark_tree_dirty(&mut boundary);
    let outcome = view.rebuild_outcome(&mut boundary, &mut ctx);
    assert_eq!(outcome, RebuildOutcome::NoChange, "body is equal");
    assert_eq!(
        boundary.cache.borrow().capture_id,
        Some(first),
        "rebuild kept capture"
    );
    let cached_render_size = boundary.cache.borrow().cached_size;
    let second_size = layout(&mut boundary, constraints, EdgeInsets::ZERO);
    eprintln!(
        "body={}, outcome={outcome:?}, layout ran, prior render size={cached_render_size:?}, new layout={second_size:?}, layout dropped={}",
        std::any::type_name::<V>(),
        boundary.cache.borrow().capture_id.is_none()
    );
    assert_eq!(
        boundary.cache.borrow().capture_id,
        Some(first),
        "equal layout mapping must keep capture"
    );
}
#[test]
fn rect_rendered_larger_than_laid_out_keeps_capture_across_relayout() {
    prove_body(
        RectView::filled(Color::RED).size(40.0, 40.0),
        Size::new(40.0, 40.0),
    );
}
#[test]
fn framed_canvas_rendered_larger_than_laid_out_keeps_capture_across_relayout() {
    prove_body(
        CanvasView::new(|ctx, size| ctx.fill_rect(Rect::new(Point::ZERO, size), Color::RED))
            .frame_size(40.0, 40.0),
        Size::new(40.0, 40.0),
    );
}
#[test]
fn rect_stack_rendered_larger_than_laid_out_keeps_capture_across_relayout() {
    prove_body(
        HStack::new((
            RectView::filled(Color::RED).size(40.0, 40.0),
            RectView::filled(Color::RED).size(40.0, 40.0),
        ))
        .spacing(0.0),
        Size::new(80.0, 40.0),
    );
}
#[test]
fn frame_filling_the_render_size_keeps_capture_across_relayout() {
    prove_body(
        CanvasView::new(|ctx, size| ctx.fill_rect(Rect::new(Point::ZERO, size), Color::RED))
            .frame_size(300.0, 100.0),
        Size::new(300.0, 100.0),
    );
}
#[test]
fn unsized_rect_keeps_capture_across_relayout() {
    prove_body(RectView::filled(Color::RED), Size::new(300.0, 100.0));
}
fn fixed_boundary() -> RepaintBoundaryElement {
    RectView::filled(Color::RED)
        .size(40.0, 40.0)
        .repaint_boundary()
        .build(&mut BuildContext::new(&Environment::default()))
}
/// `count` proposals that differ in width and all produce the same size.
fn proposals(count: usize) -> impl Iterator<Item = BoxConstraints> {
    (0..count).map(|index| BoxConstraints::loose(Size::new(100.0 + 50.0 * index as f32, 100.0)))
}
/// Lay the boundary out under each of `sets` proposals per pass, render, and
/// report for every pass after the first whether it replayed the capture.
fn replays_per_pass(sets: usize, passes: usize) -> Vec<bool> {
    let mut boundary = fixed_boundary();
    let mut replays = Vec::new();
    for pass in 0..=passes {
        let before = boundary.cache.borrow().capture_id;
        for proposal in proposals(sets) {
            layout(&mut boundary, proposal, EdgeInsets::ZERO);
        }
        let current = capture(&mut boundary, Size::new(40.0, 40.0));
        if pass > 0 {
            replays.push(Some(current) == before);
        }
    }
    replays
}
#[test]
fn ten_layout_sets_keep_capture_for_ten_passes() {
    assert_eq!(replays_per_pass(10, 10), [true; 10]);
}
#[test]
fn eleven_layout_sets_recapture_each_pass() {
    assert_eq!(replays_per_pass(11, 10), [false; 10]);
}
#[test]
fn layout_with_a_full_memo_allocates_nothing() {
    use crate::alloc_counter::AllocSnapshot;

    let mut boundary = fixed_boundary();
    let mut owner = LayoutOwner::new();
    let env = Environment::default();
    let tx = Transaction::default();
    let mut cx = LayoutCtx::new(
        &mut owner,
        &env,
        &tx,
        std::time::Instant::now(),
        None,
        None,
        None,
        EdgeInsets::ZERO,
    );
    // One proposal more than the memo holds: every call below either finds
    // its entry at the last slot or evicts the least recently used one.
    let cycle: Vec<_> = proposals(LAYOUT_MEMO_CAPACITY + 1).collect();
    for &proposal in &cycle {
        boundary.layout(proposal, &mut cx);
    }
    capture(&mut boundary, Size::new(40.0, 40.0));

    let before = AllocSnapshot::current_thread();
    for &proposal in cycle.iter().cycle().take(100) {
        boundary.layout(proposal, &mut cx);
    }
    for &proposal in cycle[..LAYOUT_MEMO_CAPACITY].iter().cycle().take(100) {
        boundary.layout(proposal, &mut cx);
    }
    let cost = AllocSnapshot::current_thread().delta_since(before);
    assert_eq!(cost.allocs, 0);
}
// Every mounted boundary carries the memo inline, so its size is a budget:
// a larger entry or capacity shows up here before it shows up in a profile.
#[test]
fn a_boundary_element_is_608_bytes_of_which_the_memo_is_440() {
    assert_eq!(LAYOUT_MEMO_CAPACITY, 10);
    assert_eq!(std::mem::size_of::<Option<LayoutMemoEntry>>(), 44);
    assert_eq!(
        std::mem::size_of::<[Option<LayoutMemoEntry>; LAYOUT_MEMO_CAPACITY]>(),
        440
    );
    assert_eq!(std::mem::size_of::<RepaintBoundaryElement>(), 608);
}
#[test]
fn unknown_constraints_bust_even_with_same_size() {
    let mut boundary = fixed_boundary();
    layout(
        &mut boundary,
        BoxConstraints::loose(Size::new(100.0, 100.0)),
        EdgeInsets::ZERO,
    );
    let before = capture(&mut boundary, Size::new(40.0, 40.0));
    layout(
        &mut boundary,
        BoxConstraints::loose(Size::new(120.0, 100.0)),
        EdgeInsets::ZERO,
    );
    assert_ne!(capture(&mut boundary, Size::new(40.0, 40.0)), before);
}
#[test]
fn safe_area_is_part_of_layout_key() {
    let mut boundary = fixed_boundary();
    let c = BoxConstraints::tight(Size::new(40.0, 40.0));
    layout(&mut boundary, c, EdgeInsets::ZERO);
    let before = capture(&mut boundary, Size::new(40.0, 40.0));
    layout(&mut boundary, c, EdgeInsets::all(8.0));
    assert!(
        boundary.cache.borrow().capture_id.is_none(),
        "unknown inset key must invalidate during layout"
    );
    assert_ne!(capture(&mut boundary, Size::new(40.0, 40.0)), before);
}
#[test]
fn forced_description_busts_equal_body() {
    let env = Environment::default();
    let mut ctx = BuildContext::new(&env);
    let view = RectView::filled(Color::RED).repaint_boundary();
    let mut boundary = view.build(&mut ctx);
    let size = Size::new(40.0, 40.0);
    layout(&mut boundary, BoxConstraints::tight(size), EdgeInsets::ZERO);
    let before = capture(&mut boundary, size);
    ctx.set_full_tree_description_forced(true);
    Reconciler::mark_tree_dirty(&mut boundary);
    assert_eq!(
        view.rebuild_outcome(&mut boundary, &mut ctx),
        RebuildOutcome::NoChange
    );
    assert_ne!(capture(&mut boundary, size), before);
}
#[test]
fn render_size_change_busts_without_layout() {
    let mut boundary = fixed_boundary();
    let before = capture(&mut boundary, Size::new(40.0, 40.0));
    assert_ne!(capture(&mut boundary, Size::new(80.0, 40.0)), before);
}

struct LayoutEventLeaf(ElementId);
impl Element for LayoutEventLeaf {
    fn element_id(&self) -> ElementId {
        self.0
    }
    fn layout(&mut self, c: BoxConstraints, _: &mut LayoutCtx) -> Size {
        c.constrain(Size::new(40.0, 40.0))
    }
    fn render(&self, cx: &mut RenderContext, size: Size) {
        cx.fill_rect(Rect::new(Point::ZERO, size), Color::RED);
    }
    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }
    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}
impl EventHandler for LayoutEventLeaf {
    fn on_event(&mut self, _: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
        EventOutcome::layout()
    }
}
#[test]
fn layout_event_through_the_boundary_hook_drops_capture() {
    let mut boundary =
        RepaintBoundaryElement::for_test(ElementNode::new(LayoutEventLeaf(ElementId::new())));
    let size = Size::new(40.0, 40.0);
    capture(&mut boundary, size);
    let ctx = EventContext::new(crate::component::EventPhase::Target, boundary.id);
    EventHandler::on_event(
        &mut boundary,
        &InputEvent::MouseLeft {
            timestamp: crate::component::EventTimestamp::now(),
        },
        &ctx,
        Rect::new(Point::ZERO, size),
    );
    assert!(boundary.cache.borrow().capture_id.is_none());
}

#[test]
fn event_invalidation_defers_capture_retirement() {
    use crate::alloc_counter::AllocSnapshot;

    let mut boundary =
        RepaintBoundaryElement::for_test(ElementNode::new(LayoutEventLeaf(ElementId::new())));
    let size = Size::new(40.0, 40.0);
    let constraints = BoxConstraints::tight(size);
    layout(&mut boundary, constraints, EdgeInsets::ZERO);
    let captured = capture(&mut boundary, size);
    let ctx = EventContext::new(crate::component::EventPhase::Target, boundary.id);
    let event = InputEvent::MouseLeft {
        timestamp: crate::component::EventTimestamp::now(),
    };
    let before = AllocSnapshot::current_thread();
    for _ in 0..100 {
        EventHandler::on_event(&mut boundary, &event, &ctx, Rect::new(Point::ZERO, size));
    }
    let cost = AllocSnapshot::current_thread().delta_since(before);
    eprintln!(
        "event invalidation: {} allocations, {} deallocations / {} retired bytes",
        cost.allocs, cost.deallocs, cost.dealloc_bytes
    );
    assert_eq!(cost.allocs, 0);
    assert_eq!(
        cost.deallocs, 0,
        "retire captures only when rendering or unmounting"
    );
    assert!(boundary.cache.borrow().capture_id.is_none());
    // A known layout proposal cannot make the invalidated capture live again.
    layout(&mut boundary, constraints, EdgeInsets::ZERO);
    let fresh = capture(&mut boundary, size);
    assert_ne!(fresh, captured);
    assert_eq!(capture(&mut boundary, size), fresh);
}

struct ChangingLayout(
    Arc<std::sync::Mutex<Size>>,
    ElementId,
    Arc<std::sync::atomic::AtomicUsize>,
);
impl Element for ChangingLayout {
    fn element_id(&self) -> ElementId {
        self.1
    }
    fn layout(&mut self, c: BoxConstraints, _: &mut LayoutCtx) -> Size {
        c.constrain(*self.0.lock().unwrap())
    }
    fn render(&self, cx: &mut RenderContext, size: Size) {
        self.2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        cx.fill_rect(Rect::new(Point::ZERO, size), Color::RED);
    }
}
#[test]
fn known_constraints_with_changed_layout_size_bust() {
    let size = Arc::new(std::sync::Mutex::new(Size::new(40.0, 40.0)));
    let mut boundary = RepaintBoundaryElement::for_test(ElementNode::new(ChangingLayout(
        size.clone(),
        ElementId::new(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    )));
    let c = BoxConstraints::loose(Size::new(300.0, 100.0));
    layout(&mut boundary, c, EdgeInsets::ZERO);
    let before = capture(&mut boundary, Size::new(300.0, 100.0));
    *size.lock().unwrap() = Size::new(60.0, 40.0);
    layout(&mut boundary, c, EdgeInsets::ZERO);
    assert_ne!(capture(&mut boundary, Size::new(300.0, 100.0)), before);
}

#[test]
fn unknown_transient_proposal_busts_even_when_final_key_is_known() {
    let mut boundary = fixed_boundary();
    let a = BoxConstraints::loose(Size::new(100.0, 100.0));
    let b = BoxConstraints::loose(Size::new(150.0, 100.0));
    let c = BoxConstraints::loose(Size::new(200.0, 100.0));
    layout(&mut boundary, b, EdgeInsets::ZERO);
    layout(&mut boundary, a, EdgeInsets::ZERO);
    let before = capture(&mut boundary, Size::new(40.0, 40.0));
    layout(&mut boundary, c, EdgeInsets::ZERO);
    layout(&mut boundary, a, EdgeInsets::ZERO);
    assert_ne!(capture(&mut boundary, Size::new(40.0, 40.0)), before);
}

#[test]
fn return_to_known_insets_does_not_replay_other_keys_capture() {
    let mut boundary = fixed_boundary();
    let c = BoxConstraints::tight(Size::new(40.0, 40.0));
    layout(&mut boundary, c, EdgeInsets::ZERO);
    capture(&mut boundary, Size::new(40.0, 40.0));
    layout(&mut boundary, c, EdgeInsets::all(8.0));
    let inset_capture = capture(&mut boundary, Size::new(40.0, 40.0));
    layout(&mut boundary, c, EdgeInsets::ZERO);
    assert_ne!(capture(&mut boundary, Size::new(40.0, 40.0)), inset_capture);
}

#[test]
fn captured_slot_survives_moves_on_both_sides_and_repeated_mru() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let renders = Arc::new(AtomicUsize::new(0));
    let size = Size::new(40.0, 40.0);
    let mut boundary = RepaintBoundaryElement::for_test(ElementNode::new(ChangingLayout(
        Arc::new(std::sync::Mutex::new(size)),
        ElementId::new(),
        renders.clone(),
    )));
    let proposal = |width| BoxConstraints::loose(Size::new(width, 100.0));
    for width in [100.0, 150.0, 200.0, 250.0] {
        layout(&mut boundary, proposal(width), EdgeInsets::ZERO);
    }
    let before = capture(&mut boundary, size);
    let render_count = renders.load(Ordering::Relaxed);
    for width in [200.0, 150.0, 200.0, 200.0, 250.0] {
        layout(&mut boundary, proposal(width), EdgeInsets::ZERO);
    }
    assert_eq!(capture(&mut boundary, size), before);
    assert_eq!(renders.load(Ordering::Relaxed), render_count);
}

/// What the memo must decide, stated without slots. A capture replays while
/// every proposal since it was taken was known with the size it produced
/// before, and the last of them is the proposal the capture was taken under.
#[derive(Default)]
struct MemoModel {
    /// Known proposals and the size each produced, most recently used first.
    known: Vec<(BoxConstraints, Size)>,
    captured_under: Option<BoxConstraints>,
    last: Option<BoxConstraints>,
    capture_live: bool,
}
impl MemoModel {
    fn layout(&mut self, proposal: BoxConstraints, size: Size) {
        let position = self.known.iter().position(|(known, _)| *known == proposal);
        if !position.is_some_and(|index| self.known[index].1 == size) {
            self.capture_live = false;
        }
        match position {
            Some(index) => {
                self.known.remove(index);
            }
            None => self.known.truncate(LAYOUT_MEMO_CAPACITY - 1),
        }
        self.known.insert(0, (proposal, size));
        self.last = Some(proposal);
    }
    /// Whether this render replays. One that does not takes a capture.
    fn render(&mut self) -> bool {
        let replays = self.capture_live && self.captured_under == self.last;
        if !replays {
            self.capture_live = true;
            self.captured_under = self.last;
        }
        replays
    }
}
#[test]
fn replay_decisions_match_a_slot_free_model_over_random_layout_sequences() {
    let child_size = Arc::new(std::sync::Mutex::new(Size::new(40.0, 40.0)));
    let mut boundary = RepaintBoundaryElement::for_test(ElementNode::new(ChangingLayout(
        child_size.clone(),
        ElementId::new(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    )));
    let mut model = MemoModel::default();
    let render_size = Size::new(300.0, 100.0);
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut below = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound as u64) as usize
    };
    let mut previous = capture(&mut boundary, render_size);
    assert!(!model.render());
    let (mut replays, mut captures) = (0, 0);
    // The working set runs from one proposal to three more than the memo
    // holds, so captured entries sit at every slot and are evicted too.
    let mut working_set = 1;
    for step in 0..6000 {
        if below(25) == 0 {
            working_set = 1 + below(LAYOUT_MEMO_CAPACITY + 3);
        }
        if below(60) == 0 {
            let mut size = child_size.lock().unwrap();
            size.width = if size.width == 40.0 { 60.0 } else { 40.0 };
        }
        for _ in 0..below(2 * working_set + 1) {
            let proposal =
                BoxConstraints::loose(Size::new(100.0 + 10.0 * below(working_set) as f32, 100.0));
            let size = layout(&mut boundary, proposal, EdgeInsets::ZERO);
            model.layout(proposal, size);
        }
        // A pass ends where it began more often than chance would have it.
        if below(2) == 0
            && let Some(proposal) = model.captured_under
        {
            let size = layout(&mut boundary, proposal, EdgeInsets::ZERO);
            model.layout(proposal, size);
        }
        let current = capture(&mut boundary, render_size);
        let replayed = current == previous;
        assert_eq!(replayed, model.render(), "step {step}");
        if replayed {
            replays += 1;
        } else {
            captures += 1;
        }
        previous = current;
    }
    assert!(replays > 1000 && captures > 1000, "{replays} / {captures}");
}
