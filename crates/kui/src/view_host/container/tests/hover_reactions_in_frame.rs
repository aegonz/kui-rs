//! A hover change found by the post-layout hover refresh is finished inside
//! the `layout()` call that found it.
//!
//! The refresh runs after the frame's rebuild and layout passes. Without a
//! settle step, the work a hover reaction asks for (a rebuild and paint mark
//! from a hover binding, an attributed relayout like a scrollbar's) waits for
//! the next frame. The hover then shows a frame late, or the next frame draws
//! again what the window already shows.

use super::*;
use crate::component::{BuildContext, DirtyFlags, LayoutCtx, RebuildOutcome};
use crate::frame::Lane;
use crate::layout::BoxConstraints;
use crate::reactive::DirtyRegistry;
use crate::render::RenderContext;
use std::sync::atomic::AtomicU32;

/// What a probe's `PointerEntered` handler asks for.
#[derive(Clone, Copy, Debug)]
enum Reaction {
    /// Mark the probe for rebuild and paint, as a hover binding write does.
    Marks,
    /// Mark the probe for paint only, as a `DirtyKind::Paint` observable
    /// write or a paint-lane mark does: no rebuild is asked for.
    PaintMark,
    /// Ask for the probe's own relayout, as a scrollbar asks for its scroll
    /// view's.
    Layout,
}

#[derive(Default)]
struct ProbeLog {
    enters: AtomicU32,
    leaves: AtomicU32,
    rebuilds: AtomicU32,
    /// Layout passes of the probe since its last `PointerEntered`.
    layouts_since_enter: AtomicU32,
}

impl ProbeLog {
    fn enters(&self) -> u32 {
        self.enters.load(Ordering::SeqCst)
    }

    fn leaves(&self) -> u32 {
        self.leaves.load(Ordering::SeqCst)
    }

    fn rebuilds(&self) -> u32 {
        self.rebuilds.load(Ordering::SeqCst)
    }

    fn layouts_since_enter(&self) -> u32 {
        self.layouts_since_enter.load(Ordering::SeqCst)
    }
}

/// A 100x40 leaf that reacts to hover as `reaction` says: a hit-testing
/// leaf, or with `passive` a passive-hover anchor (as a tooltip anchor is).
/// Its view describes nothing that changes, so its rebuild reports no
/// change.
#[derive(Clone)]
struct Probe {
    id: ElementId,
    reaction: Reaction,
    passive: bool,
    log: Arc<ProbeLog>,
}

struct ProbeElement {
    id: ElementId,
    reaction: Reaction,
    passive: bool,
    log: Arc<ProbeLog>,
    registry: Option<Arc<DirtyRegistry>>,
    dirty: DirtyFlags,
}

impl View for Probe {
    type Element = ProbeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ProbeElement {
            id: self.id,
            reaction: self.reaction,
            passive: self.passive,
            log: Arc::clone(&self.log),
            registry: ctx.dirty_registry().cloned(),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        _element: &mut Self::Element,
        _ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        self.log.rebuilds.fetch_add(1, Ordering::SeqCst);
        RebuildOutcome::NoChange
    }
}

impl Element for ProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.log.layouts_since_enter.fetch_add(1, Ordering::SeqCst);
        constraints.constrain(Size::new(100.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        !self.passive
    }

    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        self.passive
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl EventHandler for ProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                self.log.enters.fetch_add(1, Ordering::SeqCst);
                self.log.layouts_since_enter.store(0, Ordering::SeqCst);
                match self.reaction {
                    Reaction::Marks => {
                        let registry = self.registry.as_ref().expect("a mounted probe");
                        registry.mark_dirty(self.id);
                        registry.mark_lane(self.id, Lane::Paint);
                        EventOutcome::handled()
                    }
                    Reaction::PaintMark => {
                        let registry = self.registry.as_ref().expect("a mounted probe");
                        registry.mark_lane(self.id, Lane::Paint);
                        EventOutcome::handled()
                    }
                    Reaction::Layout => EventOutcome::layout().with_layout_target(self.id),
                }
            }
            InputEvent::MouseLeft { .. } => {
                self.log.leaves.fetch_add(1, Ordering::SeqCst);
                EventOutcome::handled()
            }
            _ => EventOutcome::ignored(),
        }
    }
}

/// A 100-wide spacer, 40 tall until `lifted` is set and 0 after. Only this
/// scope reads `lifted`, so lifting it rebuilds the spacer alone.
fn spacer(lifted: &Observable<bool>) -> impl View {
    let lifted = lifted.clone();
    Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
        let height = if ctx.read(&lifted) { 0.0 } else { 40.0 };
        RectView::new().size(100.0, height)
    })
}

struct Rig {
    container: ViewContainer,
    lifted: Observable<bool>,
    a: (ElementId, Arc<ProbeLog>),
    b: (ElementId, Arc<ProbeLog>),
}

/// The spacer above probes A and B, each 40 tall with no spacing. Before the
/// lift A spans y 40..80 and B 80..120; after it A spans 0..40 and B 40..80.
fn rig(reaction: Reaction) -> Rig {
    rig_of(reaction, false)
}

/// [`rig`], with passive-hover anchors for probes when `passive` is set.
fn rig_of(reaction: Reaction, passive: bool) -> Rig {
    let lifted = Observable::new(false);
    let a = (ElementId::new(), Arc::new(ProbeLog::default()));
    let b = (ElementId::new(), Arc::new(ProbeLog::default()));
    let (view_lifted, view_a, view_b) = (lifted.clone(), a.clone(), b.clone());
    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            VStack::new((
                spacer(&view_lifted),
                Probe {
                    id: view_a.0,
                    reaction,
                    passive,
                    log: Arc::clone(&view_a.1),
                },
                Probe {
                    id: view_b.0,
                    reaction,
                    passive,
                    log: Arc::clone(&view_b.1),
                },
            ))
            .spacing(0.0),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(400.0, 300.0));
    frame(&mut container);
    Rig {
        container,
        lifted,
        a,
        b,
    }
}

/// One frame's rebuild and layout, as the frame step runs them.
fn frame(container: &mut ViewContainer) {
    container.rebuild();
    container.layout();
}

fn moved(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    }
}

/// Rest the pointer on `(x, y)`, let the frame it asks for run, and drop the
/// scheduler's lane requests, so a request found later was made after this.
fn rest_pointer(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(moved(x, y));
    frame(container);
    let scheduler = Arc::clone(container.scheduler());
    let fired = scheduler.fire_at(scheduler.current_frame_time());
    scheduler.recycle(fired);
    assert!(
        !container.needs_rebuild() && !container.needs_layout(),
        "precondition: the pointer frame leaves no work"
    );
    assert_eq!(
        scheduler.next_wake(),
        None,
        "precondition: nothing requested"
    );
}

/// Lifting the spacer moves B under a pointer resting on A. The frame that
/// moves B hovers it and runs the rebuild its hover marks ask for, so it
/// leaves no rebuild, no mark and no lane request for a next frame.
#[test]
fn a_hover_mark_from_the_post_layout_refresh_is_rebuilt_in_the_same_frame() {
    let mut rig = rig(Reaction::Marks);
    rest_pointer(&mut rig.container, 50.0, 60.0);
    assert_eq!(rig.container.interaction_state().hovered(), Some(rig.a.0));
    let b_rebuilds = rig.b.1.rebuilds();

    rig.lifted.set(true);
    frame(&mut rig.container);

    assert_eq!(
        rig.container.interaction_state().hovered(),
        Some(rig.b.0),
        "the lift moves B under the pointer"
    );
    assert_eq!((rig.a.1.leaves(), rig.b.1.enters()), (1, 1));
    assert_eq!(
        rig.b.1.rebuilds(),
        b_rebuilds + 1,
        "B's hover mark is rebuilt in the frame that hovered it"
    );
    assert!(
        !rig.container.needs_rebuild(),
        "the frame leaves no rebuild"
    );
    assert!(
        !rig.container.dirty_registry().has_dirty(),
        "the frame leaves no mark"
    );
    assert!(!rig.container.needs_layout(), "the frame leaves no layout");
    assert_eq!(
        rig.container.scheduler().next_wake(),
        None,
        "the frame asks for no next frame"
    );
}

/// The same lift, with a hover reaction that marks B for paint only and asks
/// for no rebuild. The frame that hovers B still applies that mark before it
/// renders, so it leaves no mark and asks for no next frame: a mark left
/// here would wake a frame that repaints what this one already paints.
#[test]
fn a_paint_only_hover_mark_from_the_post_layout_refresh_is_applied_in_the_same_frame() {
    let mut rig = rig(Reaction::PaintMark);
    rest_pointer(&mut rig.container, 50.0, 60.0);
    assert_eq!(rig.container.interaction_state().hovered(), Some(rig.a.0));

    rig.lifted.set(true);
    frame(&mut rig.container);

    assert_eq!(
        rig.container.interaction_state().hovered(),
        Some(rig.b.0),
        "the lift moves B under the pointer"
    );
    assert_eq!((rig.a.1.leaves(), rig.b.1.enters()), (1, 1));
    assert!(
        !rig.container.dirty_registry().has_dirty(),
        "B's paint mark is applied in the frame that hovered it"
    );
    assert!(
        !rig.container.needs_rebuild() && !rig.container.needs_layout(),
        "the frame leaves no rebuild and no layout"
    );
    assert_eq!(
        rig.container.scheduler().next_wake(),
        None,
        "the frame asks for no next frame"
    );
}

/// The same lift, with a hover reaction that asks for a relayout: the frame
/// that hovers B lays B out again before it returns, and asks for no next
/// frame.
#[test]
fn a_hover_relayout_from_the_post_layout_refresh_runs_in_the_same_frame() {
    let mut rig = rig(Reaction::Layout);
    rest_pointer(&mut rig.container, 50.0, 60.0);
    assert_eq!(rig.container.interaction_state().hovered(), Some(rig.a.0));

    rig.lifted.set(true);
    frame(&mut rig.container);

    assert_eq!(rig.container.interaction_state().hovered(), Some(rig.b.0));
    assert_eq!((rig.a.1.leaves(), rig.b.1.enters()), (1, 1));
    assert!(
        rig.b.1.layouts_since_enter() >= 1,
        "B's relayout runs in the frame that hovered it"
    );
    assert!(!rig.container.needs_layout(), "the frame leaves no layout");
    assert!(
        !rig.container.dirty_registry().has_layout_changed(),
        "the frame leaves no attributed relayout"
    );
    assert!(
        !rig.container.needs_rebuild(),
        "the frame leaves no rebuild"
    );
    assert_eq!(
        rig.container.scheduler().next_wake(),
        None,
        "the relayout the frame ran asks for no next frame"
    );
}

/// The passive-hover refresh (tooltip anchors) finishes its reactions in the
/// same frame too: the lift moves passive anchor B under the pointer, and
/// the frame that switches the anchor rebuilds B's hover marks.
#[test]
fn a_passive_hover_mark_from_the_post_layout_refresh_is_rebuilt_in_the_same_frame() {
    let mut rig = rig_of(Reaction::Marks, true);
    rest_pointer(&mut rig.container, 50.0, 60.0);
    assert_eq!(
        (rig.a.1.enters(), rig.b.1.enters()),
        (1, 0),
        "precondition: the pointer rests on anchor A"
    );
    let b_rebuilds = rig.b.1.rebuilds();

    rig.lifted.set(true);
    frame(&mut rig.container);

    assert_eq!(
        (rig.a.1.leaves(), rig.b.1.enters()),
        (1, 1),
        "the lift moves anchor B under the pointer"
    );
    assert_eq!(
        rig.b.1.rebuilds(),
        b_rebuilds + 1,
        "B's hover mark is rebuilt in the frame that hovered it"
    );
    assert!(
        !rig.container.needs_rebuild(),
        "the frame leaves no rebuild"
    );
    assert!(
        !rig.container.dirty_registry().has_dirty(),
        "the frame leaves no mark"
    );
    assert_eq!(
        rig.container.scheduler().next_wake(),
        None,
        "the frame asks for no next frame"
    );
}

/// A layout that moves content without changing what is under the pointer
/// settles nothing: no extra pass, so no second hit test. The same holds
/// with the pointer outside the window.
#[test]
fn a_layout_that_changes_no_hover_runs_no_settle_pass() {
    for (label, rest) in [
        ("below both probes", Some((50.0, 200.0))),
        ("outside", None),
    ] {
        let mut rig = rig(Reaction::Marks);
        match rest {
            Some((x, y)) => rest_pointer(&mut rig.container, x, y),
            None => {
                rig.container.handle_input(InputEvent::MouseLeft {
                    timestamp: EventTimestamp::now(),
                });
                frame(&mut rig.container);
            }
        }
        let passes = rig.container.hover_settle_passes();

        rig.lifted.set(true);
        frame(&mut rig.container);

        assert_eq!(
            rig.container.interaction_state().hovered(),
            None,
            "{label}: nothing is hovered"
        );
        assert_eq!(
            rig.container.hover_settle_passes(),
            passes,
            "{label}: a layout that changes no hover runs no settle pass"
        );
        assert_eq!((rig.a.1.enters(), rig.b.1.enters()), (0, 0), "{label}");
    }
}

/// A hover reaction that moves its own element away from the pointer, and
/// back on leave, would change the hover on every pass. The frame stops
/// after a bounded number of settle passes and leaves the rest as work for
/// the next frame, as every frame did before the settle step existed.
#[test]
fn a_hover_reaction_that_keeps_moving_content_stops_after_bounded_passes() {
    #[derive(Clone)]
    struct Shy {
        id: ElementId,
        pushed: Observable<bool>,
        log: Arc<ProbeLog>,
    }

    struct ShyElement {
        id: ElementId,
        pushed: Observable<bool>,
        log: Arc<ProbeLog>,
    }

    impl View for Shy {
        type Element = ShyElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            ShyElement {
                id: self.id,
                pushed: self.pushed.clone(),
                log: Arc::clone(&self.log),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for ShyElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(100.0, 40.0))
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn participates_in_hit_testing(&self) -> bool {
            true
        }

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }
    }

    impl EventHandler for ShyElement {
        fn on_event(
            &mut self,
            event: &InputEvent,
            _ctx: &EventContext,
            _bounds: Rect,
        ) -> EventOutcome {
            match event {
                InputEvent::PointerEntered { .. } => {
                    self.log.enters.fetch_add(1, Ordering::SeqCst);
                    self.pushed.set(true);
                    EventOutcome::handled()
                }
                InputEvent::MouseLeft { .. } => {
                    self.log.leaves.fetch_add(1, Ordering::SeqCst);
                    self.pushed.set(false);
                    EventOutcome::handled()
                }
                _ => EventOutcome::ignored(),
            }
        }
    }

    // The spacer is 40 tall while `pushed` is set: hovering the probe at
    // y 0..40 pushes it to 40..80, off the pointer at y 20, and leaving it
    // brings it back.
    let pushed = Observable::new(false);
    let id = ElementId::new();
    let log = Arc::new(ProbeLog::default());
    let (view_pushed, view_log) = (pushed.clone(), Arc::clone(&log));
    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        let spacer_pushed = view_pushed.clone();
        Box::new(
            VStack::new((
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let height = if ctx.read(&spacer_pushed) { 40.0 } else { 0.0 };
                    RectView::new().size(100.0, height)
                }),
                Shy {
                    id,
                    pushed: view_pushed.clone(),
                    log: Arc::clone(&view_log),
                },
            ))
            .spacing(0.0),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(400.0, 300.0));
    frame(&mut container);

    // The move hovers the probe through the input path, which pushes it.
    container.handle_input(moved(50.0, 20.0));
    assert_eq!((log.enters(), log.leaves()), (1, 0));
    let passes = container.hover_settle_passes();

    // This frame lays the probe out pushed, and its post-layout refresh
    // leaves it. Each settle pass flips the hover once more.
    frame(&mut container);

    assert_eq!(
        container.hover_settle_passes() - passes,
        u64::from(MAX_HOVER_SETTLE_PASSES),
        "the frame stops after the bound"
    );
    let flips = log.enters() + log.leaves() - 1;
    assert_eq!(
        flips,
        u32::from(MAX_HOVER_SETTLE_PASSES) + 1,
        "the frame's own refresh and each settle pass flip the hover once"
    );
    assert!(
        container.needs_rebuild(),
        "the last flip's write is left for the next frame"
    );
}

/// The bounded-passes case with a reaction that asks for a relayout and
/// marks nothing: the probe shrinks off the pointer when hovered and grows
/// back under it when left. Past the bound the last flip's relayout is left
/// for the next frame. No mark woke the window for it, so the redraw request
/// the settle held back is the only thing that asks for that frame, and the
/// settle must make it.
#[test]
fn a_hover_relayout_left_past_the_bound_asks_for_the_next_frame() {
    struct Shrinker {
        id: ElementId,
        log: Arc<ProbeLog>,
    }

    struct ShrinkerElement {
        id: ElementId,
        shrunk: bool,
        log: Arc<ProbeLog>,
    }

    impl View for Shrinker {
        type Element = ShrinkerElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            ShrinkerElement {
                id: self.id,
                shrunk: false,
                log: Arc::clone(&self.log),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for ShrinkerElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            let height = if self.shrunk { 20.0 } else { 40.0 };
            constraints.constrain(Size::new(100.0, height))
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn participates_in_hit_testing(&self) -> bool {
            true
        }

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }
    }

    impl EventHandler for ShrinkerElement {
        fn on_event(
            &mut self,
            event: &InputEvent,
            _ctx: &EventContext,
            _bounds: Rect,
        ) -> EventOutcome {
            match event {
                InputEvent::PointerEntered { .. } => {
                    self.log.enters.fetch_add(1, Ordering::SeqCst);
                    self.shrunk = true;
                    EventOutcome::layout()
                }
                InputEvent::MouseLeft { .. } => {
                    self.log.leaves.fetch_add(1, Ordering::SeqCst);
                    self.shrunk = false;
                    EventOutcome::layout()
                }
                _ => EventOutcome::ignored(),
            }
        }
    }

    // The probe spans y 0..40, and 0..20 while hovered: hovering it at y 30
    // shrinks it off the pointer, and leaving it grows it back under.
    let id = ElementId::new();
    let log = Arc::new(ProbeLog::default());
    let view_log = Arc::clone(&log);
    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            VStack::new((
                RectView::new().size(100.0, 0.0),
                Shrinker {
                    id,
                    log: Arc::clone(&view_log),
                },
            ))
            .spacing(0.0),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(400.0, 300.0));
    frame(&mut container);

    // The move hovers the probe through the input path, which shrinks it.
    // Drop the move's own redraw request, so a request found after the
    // frame was made by the frame.
    container.handle_input(moved(50.0, 30.0));
    assert_eq!((log.enters(), log.leaves()), (1, 0));
    let scheduler = Arc::clone(container.scheduler());
    let fired = scheduler.fire_at(scheduler.current_frame_time());
    scheduler.recycle(fired);
    assert_eq!(
        scheduler.next_wake(),
        None,
        "precondition: nothing requested"
    );
    let passes = container.hover_settle_passes();

    // The frame lays the probe out shrunk and its refresh leaves it; each
    // settle pass flips the hover once more.
    frame(&mut container);

    assert_eq!(
        container.hover_settle_passes() - passes,
        u64::from(MAX_HOVER_SETTLE_PASSES),
        "the frame stops after the bound"
    );
    assert_eq!(
        log.enters() + log.leaves() - 1,
        u32::from(MAX_HOVER_SETTLE_PASSES) + 1,
        "the frame's own refresh and each settle pass flip the hover once"
    );
    assert!(
        container.needs_layout(),
        "the last flip's relayout is left for the next frame"
    );
    assert!(
        !container.dirty_registry().has_dirty(),
        "the reaction marks nothing that would wake the window"
    );
    assert!(
        scheduler.next_wake().is_some(),
        "the settle asks for the frame that runs the relayout it left"
    );
}

/// A `layout()` that no render follows, run through `layout_outside_frame`
/// (as an event's pending layout and the devtools pump are), asks for the
/// frame that paints a hover change it settled: the settle drops the held
/// request when it leaves no work, counting on a render that does not come.
/// A layout outside a frame that changes no hover asks for nothing.
#[test]
fn a_layout_outside_a_frame_asks_for_the_frame_that_paints_a_settled_hover() {
    for (label, rest, hovers_b) in [
        ("on A", (50.0, 60.0), true),
        ("below both probes", (50.0, 200.0), false),
    ] {
        let mut rig = rig(Reaction::Layout);
        rest_pointer(&mut rig.container, rest.0, rest.1);

        rig.lifted.set(true);
        rig.container.rebuild();
        rig.container.layout_outside_frame();

        assert_eq!(
            rig.container.interaction_state().hovered(),
            hovers_b.then_some(rig.b.0),
            "{label}"
        );
        assert!(
            !rig.container.needs_layout() && !rig.container.needs_rebuild(),
            "{label}: the layout leaves no work"
        );
        assert_eq!(
            rig.container.scheduler().next_wake().is_some(),
            hovers_b,
            "{label}: a frame is asked for exactly when the layout settled a hover \
             change that only a render paints"
        );
    }
}

/// A settle pass's rebuild reaches the accessibility gate. The frame step
/// hands the gate only its own rebuild's result, so the settle records its
/// rebuild's result in `a11y_dirty`. Here that record is the only input that
/// makes the gate emit: a layout forced with nothing to re-lay moves no
/// bounds, and its refresh finds the pointer, placed on A without a move (as
/// the stationary-hover tests place it), over A for the first time.
#[test]
fn a_settle_rebuild_reaches_the_accessibility_gate() {
    let mut rig = rig(Reaction::Marks);
    let container = &mut rig.container;
    assert!(
        container
            .accessibility_update(true, crate::frame::WorkBudget::unbounded())
            .update
            .is_some(),
        "precondition: the first frame emits"
    );
    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_none(),
        "precondition: the gate is clean"
    );
    let a_rebuilds = rig.a.1.rebuilds();

    container
        .interaction_state_mut()
        .set_cursor_position(Some(Point::new(50.0, 60.0)));
    container.needs_layout = true;
    container.layout();

    assert_eq!(container.interaction_state().hovered(), Some(rig.a.0));
    assert_eq!(
        rig.a.1.rebuilds(),
        a_rebuilds + 1,
        "the settle rebuilds A's hover marks"
    );
    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_some(),
        "the gate sees the settle's rebuild, as it sees the frame's own"
    );
    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_none(),
        "the emit consumes it"
    );
}

/// A settle pass that lays out again keeps the overflow events the frame's
/// own pass recorded for the debug overlay. The lift re-lays a row that
/// spills past the 400-wide window, which records an overflow; B's hover
/// relayout then re-lays B and not the row, so its pass adds to the frame's
/// events instead of replacing them.
#[test]
fn a_settle_relayout_keeps_the_overflow_events_of_the_frames_layout() {
    let lifted = Observable::new(false);
    let a = (ElementId::new(), Arc::new(ProbeLog::default()));
    let b = (ElementId::new(), Arc::new(ProbeLog::default()));
    let (view_lifted, view_a, view_b) = (lifted.clone(), a.clone(), b.clone());
    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            VStack::new((
                // Two 300-wide halves in a 400-wide window: the row spills,
                // 40 tall until the lift and 0 after. The stack aligns
                // leading so A and B span x 0..100, as in `rig`.
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let height = if ctx.read(&view_lifted) { 0.0 } else { 40.0 };
                    HStack::new((
                        RectView::new().size(300.0, height),
                        RectView::new().size(300.0, height),
                    ))
                    .spacing(0.0)
                }),
                Probe {
                    id: view_a.0,
                    reaction: Reaction::Layout,
                    passive: false,
                    log: Arc::clone(&view_a.1),
                },
                Probe {
                    id: view_b.0,
                    reaction: Reaction::Layout,
                    passive: false,
                    log: Arc::clone(&view_b.1),
                },
            ))
            .spacing(0.0)
            .align_leading(),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    if container._overlay_sink_guard.is_none() {
        // `KUI_DEBUG_LAYOUT=0` turned the overlay off: own the sink anyway.
        container._overlay_sink_guard = Some(crate::layout::install_overflow_sink());
    }
    assert!(
        container
            ._overlay_sink_guard
            .as_ref()
            .is_some_and(crate::layout::OverflowSinkGuard::is_owner),
        "precondition: the container drains the overflow sink"
    );
    container.resize(Size::new(400.0, 300.0));
    frame(&mut container);
    rest_pointer(&mut container, 50.0, 60.0);
    assert_eq!(container.interaction_state().hovered(), Some(a.0));

    lifted.set(true);
    frame(&mut container);

    assert_eq!(
        container.interaction_state().hovered(),
        Some(b.0),
        "the lift moves B under the pointer"
    );
    assert!(
        b.1.layouts_since_enter() >= 1,
        "B's relayout runs in a settle pass"
    );
    assert!(
        container
            .last_overflow_events
            .iter()
            .any(|event| event.container_type == "Stack"),
        "the spill the lift's pass recorded survives the settle pass"
    );
}
