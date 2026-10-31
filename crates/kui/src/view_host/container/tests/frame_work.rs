//! FW1': the frame step's work budget reaches layout and rebuild, and what
//! they defer reaches the step as `DeferredWork`. A frame that reconciles
//! hands its rebuild the window's environment without copying it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kui_frame::Clock as _;
use parking_lot::Mutex;

use super::*;
use crate::alloc_counter::AllocSnapshot;
use crate::component::{BuildContext, DirtyFlags, Element, LayoutCtx, View};
use crate::environment::Environment;
use crate::frame::{DeferredWork, Lane, WorkBudget};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;

/// A clock that moves only when the test, or the work under test, moves it.
pub(super) struct StepClock(Mutex<Instant>);

impl StepClock {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Instant::now())))
    }

    pub(super) fn advance(&self, by: Duration) {
        *self.0.lock() += by;
    }
}

impl kui_frame::Clock for StepClock {
    fn now(&self) -> Instant {
        *self.0.lock()
    }
}

/// Mount `view` at 320 by 200 with `clock` as the work clock, and run its
/// first rebuild and layout outside any frame step.
pub(super) fn mount(view: ViewFactory, clock: &Arc<StepClock>) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view, handle, tx);
    container.set_work_clock(Arc::clone(clock) as Arc<dyn kui_frame::Clock>);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container
}

/// Run frames as the frame step does: open the budget, rebuild, lay out,
/// close it, then re-arm each deferred lane item on the dirty registry.
/// Stops after the first frame that defers nothing. Returns the frame
/// count and every item deferred, in order.
fn run_frames(
    container: &mut ViewContainer,
    clock: &StepClock,
    budget: Duration,
    limit: u32,
) -> (u32, Vec<DeferredWork>) {
    let mut all = Vec::new();
    let mut deferred = Vec::new();
    for frame in 1..=limit {
        container.begin_frame_work(clock.now() + budget);
        container.rebuild();
        container.layout();
        container.end_frame_work();
        container.take_deferred_work_into(&mut deferred);
        if deferred.is_empty() {
            return (frame, all);
        }
        for &work in &deferred {
            let DeferredWork::Lane { target, lane } = work else {
                panic!("rebuild and layout defer lane items only: {work:?}");
            };
            container.dirty_registry().mark_lane(target, lane);
            all.push(work);
        }
        deferred.clear();
    }
    panic!("still deferring after {limit} frames");
}

const CHUNK: Duration = Duration::from_millis(1);

/// A leaf whose layout runs `left` pieces of work of `CHUNK` each on the
/// test clock while the budget has room, and defers the rest. It keeps
/// `defer`'s progress contract (decision 19): one piece before the first
/// budget check.
struct Chunked {
    id: ElementId,
    left: Arc<AtomicUsize>,
    clock: Arc<StepClock>,
}

struct ChunkedElement {
    id: ElementId,
    left: Arc<AtomicUsize>,
    clock: Arc<StepClock>,
    dirty: DirtyFlags,
}

impl View for Chunked {
    type Element = ChunkedElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ChunkedElement {
            id: self.id,
            left: Arc::clone(&self.left),
            clock: Arc::clone(&self.clock),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for ChunkedElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        while self.left.load(Ordering::SeqCst) > 0 {
            self.clock.advance(CHUNK);
            self.left.fetch_sub(1, Ordering::SeqCst);
            if !ctx.budget().has(CHUNK) {
                break;
            }
        }
        if self.left.load(Ordering::SeqCst) > 0 {
            ctx.defer(Lane::Layout);
        }
        constraints.constrain(Size::new(40.0, 40.0))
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

fn chunked(clock: &Arc<StepClock>) -> (ViewContainer, ElementId, Arc<AtomicUsize>) {
    let id = ElementId::new();
    let left = Arc::new(AtomicUsize::new(0));
    let view = Chunked {
        id,
        left: Arc::clone(&left),
        clock: Arc::clone(clock),
    };
    let container = mount(Box::new(move || Box::new(view) as Box<dyn AnyView>), clock);
    (container, id, left)
}

/// 1.5 ms fits one 1 ms chunk (the first runs, the check for a second
/// fails): three chunks take three frames, and each of the first two
/// defers the element's layout once.
#[test]
fn a_layout_deferral_reaches_the_step_and_re_lays_the_element_next_frame() {
    let clock = StepClock::new();
    let (mut container, id, left) = chunked(&clock);
    left.store(3, Ordering::SeqCst);
    container.dirty_registry().mark_lane(id, Lane::Layout);
    let (frames, deferred) = run_frames(&mut container, &clock, Duration::from_micros(1_500), 10);
    assert_eq!(frames, 3);
    let item = DeferredWork::Lane {
        target: id,
        lane: Lane::Layout,
    };
    assert_eq!(deferred, [item, item]);
    assert_eq!(left.load(Ordering::SeqCst), 0);
}

#[test]
fn outside_a_frame_step_the_budget_is_unbounded_and_nothing_is_deferred() {
    let clock = StepClock::new();
    let (mut container, id, left) = chunked(&clock);
    left.store(3, Ordering::SeqCst);
    container.dirty_registry().mark_lane(id, Lane::Layout);
    container.rebuild();
    container.layout();
    let mut deferred = Vec::new();
    container.take_deferred_work_into(&mut deferred);
    assert!(deferred.is_empty(), "{deferred:?}");
    assert_eq!(left.load(Ordering::SeqCst), 0, "all three chunks ran");
}

/// A leaf whose layout does one piece of work per pass and defers the
/// rest whatever its budget, as work chunked by count does: it defers
/// outside a frame step too, where the budget is unbounded.
struct OnePerLayout {
    id: ElementId,
    left: Arc<AtomicUsize>,
}

struct OnePerLayoutElement {
    id: ElementId,
    left: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl View for OnePerLayout {
    type Element = OnePerLayoutElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        OnePerLayoutElement {
            id: self.id,
            left: Arc::clone(&self.left),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for OnePerLayoutElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.left.load(Ordering::SeqCst) > 0 {
            self.left.fetch_sub(1, Ordering::SeqCst);
        }
        if self.left.load(Ordering::SeqCst) > 0 {
            ctx.defer(Lane::Layout);
        }
        constraints.constrain(Size::new(40.0, 40.0))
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

/// No frame step collects what a layout outside one defers (an event's
/// pending layout, the devtools pump), so that layout re-arms it as it
/// returns: the window does not idle with work owed. Each pass does one
/// piece and re-arms the next.
#[test]
fn a_layout_outside_a_frame_step_re_arms_what_it_deferred() {
    let clock = StepClock::new();
    let id = ElementId::new();
    let left = Arc::new(AtomicUsize::new(0));
    let view = OnePerLayout {
        id,
        left: Arc::clone(&left),
    };
    let mut container = mount(Box::new(move || Box::new(view) as Box<dyn AnyView>), &clock);
    left.store(3, Ordering::SeqCst);
    container.dirty_registry().mark_lane(id, Lane::Layout);
    let mut deferred = Vec::new();
    let mut layouts = 0;
    while container.dirty_registry().has_layout_changed() {
        assert!(layouts < 10, "still re-armed after {layouts} layouts");
        container.layout_outside_frame();
        layouts += 1;
        container.take_deferred_work_into(&mut deferred);
        assert!(deferred.is_empty(), "left for a step: {deferred:?}");
    }
    assert_eq!(layouts, 3, "each layout re-armed the next");
    assert_eq!(left.load(Ordering::SeqCst), 0);
}

/// A view that applies queued results (task results) in its rebuild while
/// the budget has room, and defers the rest on `Lane::Rebuild`. It keeps
/// `defer`'s progress contract (decision 19): one result before the first
/// budget check.
struct Applier {
    id: ElementId,
    queue: Arc<Mutex<VecDeque<u32>>>,
    applied: Arc<Mutex<Vec<u32>>>,
    clock: Arc<StepClock>,
}

struct ApplierElement {
    id: ElementId,
    dirty: DirtyFlags,
}

const RESULT_COST: Duration = Duration::from_micros(1);

impl View for Applier {
    type Element = ApplierElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ApplierElement {
            id: self.id,
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let mut queue = self.queue.lock();
        let mut changed = false;
        while let Some(value) = queue.pop_front() {
            self.applied.lock().push(value);
            self.clock.advance(RESULT_COST);
            changed = true;
            if !ctx.budget().has(RESULT_COST) {
                break;
            }
        }
        if !queue.is_empty() {
            // The target is this view's element: the reconciler set it as
            // the context's current element before calling `rebuild`.
            ctx.defer(Lane::Rebuild);
        }
        changed
    }
}

impl Element for ApplierElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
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

/// Map FW-4's case through the `BuildContext` seam: 1,000 results of 1 µs
/// over a 100 µs budget apply 100 per frame (the 100th lands on the
/// deadline, the check for a 101st fails), in order, with none lost, and
/// each deferral targets the view's own element.
#[test]
fn task_results_split_across_frames_under_the_budget_with_none_lost() {
    const RESULTS: u32 = 1_000;
    let clock = StepClock::new();
    let id = ElementId::new();
    let queue = Arc::new(Mutex::new((0..RESULTS).collect::<VecDeque<_>>()));
    let applied = Arc::new(Mutex::new(Vec::new()));
    let view = Applier {
        id,
        queue: Arc::clone(&queue),
        applied: Arc::clone(&applied),
        clock: Arc::clone(&clock),
    };
    let mut container = mount(Box::new(move || Box::new(view) as Box<dyn AnyView>), &clock);
    // The results arrived: the task marks its view, as an async write does.
    container.dirty_registry().mark_lane(id, Lane::Rebuild);
    let (frames, deferred) = run_frames(&mut container, &clock, Duration::from_micros(100), 20);
    assert_eq!(frames, 10);
    let item = DeferredWork::Lane {
        target: id,
        lane: Lane::Rebuild,
    };
    assert_eq!(deferred, [item; 9]);
    assert!(queue.lock().is_empty());
    assert_eq!(*applied.lock(), (0..RESULTS).collect::<Vec<_>>());
}

/// A view that applies one queued result per rebuild and defers the rest
/// whatever its budget, as work chunked by count does.
struct OnePerRebuild {
    id: ElementId,
    queue: Arc<Mutex<VecDeque<u32>>>,
    applied: Arc<Mutex<Vec<u32>>>,
}

impl View for OnePerRebuild {
    type Element = ApplierElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ApplierElement {
            id: self.id,
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let mut queue = self.queue.lock();
        let Some(value) = queue.pop_front() else {
            return false;
        };
        self.applied.lock().push(value);
        if !queue.is_empty() {
            ctx.defer(Lane::Rebuild);
        }
        true
    }
}

/// The same holds for a rebuild outside a frame step: the devtools pump
/// rebuilds, and lays out only when layout is pending.
#[test]
fn a_rebuild_outside_a_frame_step_re_arms_what_it_deferred() {
    let clock = StepClock::new();
    let id = ElementId::new();
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let applied = Arc::new(Mutex::new(Vec::new()));
    let view = OnePerRebuild {
        id,
        queue: Arc::clone(&queue),
        applied: Arc::clone(&applied),
    };
    let mut container = mount(Box::new(move || Box::new(view) as Box<dyn AnyView>), &clock);
    queue.lock().extend(0..3);
    container.dirty_registry().mark_lane(id, Lane::Rebuild);
    let mut deferred = Vec::new();
    let mut rebuilds = 0;
    while container.needs_rebuild() {
        assert!(rebuilds < 10, "still re-armed after {rebuilds} rebuilds");
        container.rebuild();
        rebuilds += 1;
        container.take_deferred_work_into(&mut deferred);
        assert!(deferred.is_empty(), "left for a step: {deferred:?}");
    }
    assert_eq!(rebuilds, 3, "each rebuild re-armed the next");
    assert_eq!(*applied.lock(), [0, 1, 2]);
}

/// `defer` targets the context's current element, which a scoped
/// environment keeps; with no current element it defers nothing.
#[test]
fn a_scoped_environment_keeps_the_budget_and_the_deferrals() {
    let clock = StepClock::new();
    let env = Environment::new();
    let scoped_env = Environment::new();
    let mut ctx = BuildContext::new(&env);
    assert!(ctx.budget().is_unbounded());
    ctx.defer(Lane::Paint);
    assert!(
        ctx.take_deferred().is_empty(),
        "no current element: nothing deferred"
    );
    ctx.set_work_budget(WorkBudget::until(clock.now(), &*clock));
    let id = ElementId::new();
    // The reconciler sets this before every `View::rebuild` it drives.
    ctx.set_current_element(Some(id));
    ctx.with_environment(&scoped_env, |scoped| {
        assert!(!scoped.budget().is_unbounded());
        scoped.defer(Lane::Rebuild);
        scoped.defer(Lane::Rebuild);
    });
    ctx.defer(Lane::Layout);
    assert_eq!(
        ctx.take_deferred().as_slice(),
        [
            DeferredWork::Lane {
                target: id,
                lane: Lane::Rebuild
            },
            DeferredWork::Lane {
                target: id,
                lane: Lane::Layout
            },
        ]
    );
}

/// A distinct type per `N`, so each one inserted is its own environment
/// entry.
struct Filler<const N: usize>;

/// Run one frame whose rebuild reconciles `id`, and measure its
/// `rebuild()` call alone.
fn reconciling_frame(container: &mut ViewContainer, id: ElementId) -> AllocSnapshot {
    container.dirty_registry().mark_lane(id, Lane::Rebuild);
    let before = AllocSnapshot::current_thread();
    let rebuilt = container.rebuild();
    let delta = AllocSnapshot::current_thread().delta_since(before);
    assert!(rebuilt, "the frame reconciles its marked element");
    container.layout();
    delta
}

/// [`reconciling_frame`] after three unmeasured ones, which let one-time
/// scratch growth settle first.
fn settled_reconciling_frame(container: &mut ViewContainer, id: ElementId) -> AllocSnapshot {
    for _ in 0..3 {
        reconciling_frame(container, id);
    }
    reconciling_frame(container, id)
}

/// A reconciling frame hands the window's environment to its reconcile
/// without copying it: what its `rebuild()` allocates does not depend on
/// how many values the environment holds.
#[test]
fn a_reconciling_frame_shares_the_environment_instead_of_copying_it() {
    let clock = StepClock::new();
    let id = ElementId::new();
    let view = Applier {
        id,
        queue: Arc::default(),
        applied: Arc::default(),
        clock: Arc::clone(&clock),
    };
    let mut container = mount(Box::new(move || Box::new(view) as Box<dyn AnyView>), &clock);
    let small = settled_reconciling_frame(&mut container, id);

    let environment = container.environment_mut();
    macro_rules! fill {
        ($($n:literal)*) => { $(environment.insert(Filler::<$n>);)* };
    }
    fill!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23);
    // The write asked for a full-tree reconcile; let it run.
    container.rebuild();
    container.layout();
    let large = settled_reconciling_frame(&mut container, id);

    assert_eq!(
        large, small,
        "a reconciling frame's rebuild() allocated more with 24 more \
         environment values: it copied the environment"
    );
}

/// PPD-7: a size-class change applied inside a frame step marks the
/// full-tree reconcile for that step's rebuild and requests no frame; the
/// same change outside a step still requests one.
#[test]
fn an_in_frame_size_class_change_marks_the_reconcile_without_a_frame_request() {
    let (handle, tx) = test_runtime_and_channel();
    let mut container =
        ViewContainer::new(Box::new(|| Box::new(Empty) as Box<dyn AnyView>), handle, tx);
    // Regular: 200 to 400 points wide.
    container.update_viewport_geometry(Size::new(399.0, 300.0), 1.0);
    container.rebuild();
    container.layout();
    let _ = container.scheduler().fire_at(Instant::now());
    assert!(
        container.scheduler().requested_lanes().is_empty(),
        "the setup's request is spent"
    );
    // Expanded: 400 points and wider.
    container.update_viewport_geometry_in_frame(Size::new(400.0, 300.0), 1.0);
    assert_eq!(
        container.pending_full_tree_reconcile_reason(),
        Some(FullTreeReconcileReason::SizeClass)
    );
    assert!(
        container.scheduler().requested_lanes().is_empty(),
        "the step that applied it rebuilds next; no second frame"
    );
    container.rebuild();
    container.layout();
    assert_eq!(container.pending_full_tree_reconcile_reason(), None);
    let _ = container.scheduler().fire_at(Instant::now());
    assert!(container.scheduler().requested_lanes().is_empty());
    container.update_viewport_geometry(Size::new(399.0, 300.0), 1.0);
    assert!(
        container
            .scheduler()
            .requested_lanes()
            .contains(Lane::Rebuild),
        "outside a step the change still asks for a frame"
    );
}
