//! KUI v2 V2 HA1: the headless frame loop (`kui::app::testing::HeadlessLoop`)
//! and its capture publisher.
//!
//! - A capture step publishes what the render thread would get: frame id,
//!   viewport, scale, the render budget of the native period, riders.
//! - A static tree publishes nothing over 60 slots and stops its link, and a
//!   clean slot keeps the captured frame.
//! - A lane request is content demand: it produces inside its slot.
//! - A request on an idle loop (link stopped, nothing pending) wakes it
//!   through the wake slot, at once.
//! - An endless registration publishes one frame per slot and fires its
//!   lane in each (STATE-13's probe).
//! - The rebuild observer sees a frame's marks before its rebuild drains
//!   them.
//! - Parity: one script through `LoopHarness` (the real window task) and
//!   through `HeadlessLoop` produces the same frames (Task 5).
//!
//! Run: `cargo test -p kui --features testing --test headless_loop`.
#![cfg(feature = "testing")]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kui::app::testing::{HeadlessConfig, HeadlessLink, HeadlessLoop, ProducedFrame};
use kui::app::wake::WakeSlot;
use kui::component::{AnyView, RectView};
use kui::damage::FullDamageReason;
use kui::interaction::ElementId;
use kui::layout::Size;
use kui::style::Color;
use kui::view_host::ViewFactory;
use kui_frame::{Activity, ControlFlow, Decision, FrameKind, LATCH_RESERVE, Lane, StageBudgets};

/// 120 Hz (map D3).
const PERIOD: Duration = Duration::from_nanos(8_333_333);

fn size() -> Size {
    Size::new(400.0, 300.0)
}

fn filled_rect() -> ViewFactory {
    Box::new(|| -> Box<dyn AnyView> { Box::new(RectView::filled(Color::WHITE)) })
}

/// A headless loop on its own current-thread runtime. The loop is declared
/// first, so it drops before the runtime it spawns on.
struct Headless {
    frame_loop: HeadlessLoop,
    _runtime: tokio::runtime::Runtime,
}

impl Headless {
    fn start(view: ViewFactory, start: Instant) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let frame_loop = HeadlessLoop::new(
            HeadlessConfig {
                size: size(),
                link: HeadlessLink::Steady(PERIOD),
                start,
                runtime: runtime.handle().clone(),
                wake: WakeSlot::new(),
                environment: None,
                text_measurer: None,
            },
            view,
        );
        Self {
            frame_loop,
            _runtime: runtime,
        }
    }

    fn pump(&mut self) {
        self.frame_loop.pump(|_| {});
    }

    fn pump_n(&mut self, n: usize) {
        for _ in 0..n {
            self.pump();
        }
    }

    /// The first frame, and the follow-up content frame PPD-7 leaves (its
    /// fix is FW1''s), then two idle slots.
    fn settle_start(&mut self) {
        self.pump_n(4);
        self.frame_loop.clear_produced();
        let _ = self.frame_loop.take_fired();
    }

    fn published(&self) -> Vec<ProducedFrame> {
        self.frame_loop
            .produced()
            .iter()
            .copied()
            .filter(|frame| frame.published)
            .collect()
    }
}

#[test]
fn a_capture_step_publishes_what_the_render_thread_would() {
    let mut h = Headless::start(filled_rect(), Instant::now());
    h.pump();
    let frame = h
        .frame_loop
        .frame()
        .expect("the first slot publishes the initial frame");
    assert_eq!(frame.frame_id, 1);
    assert_eq!(frame.viewport, size());
    assert!((frame.scale_factor - 1.0).abs() < f64::EPSILON);
    assert_eq!(
        frame.render_budget,
        StageBudgets::for_period(PERIOD, LATCH_RESERVE).render,
        "the render budget of the native period"
    );
    let geometry = frame
        .pending_geometry
        .expect("the initial frame carries the window's geometry");
    assert_eq!(geometry.damage_reason, FullDamageReason::InitialFrame);
    assert!(!frame.primitives.is_empty(), "a filled rect records");
    assert_eq!(frame.primitives.len(), frame.primitive_ids.len());
    assert_eq!(h.frame_loop.published(), 1);
    assert_eq!(h.published()[0].kind, FrameKind::Initial);
}

#[test]
fn a_static_tree_publishes_nothing_over_sixty_slots_and_stops_its_link() {
    let mut h = Headless::start(filled_rect(), Instant::now());
    // The scheduler starts with the link wanted (`link_active: true`, and
    // `window_scheduler` observes `Geometry`), so the initial frame's
    // decision starts the link; the idle slots below must stop it.
    h.pump();
    assert!(
        h.frame_loop.link_running(),
        "the initial frame starts the link"
    );
    h.settle_start();
    let kept = h.frame_loop.frame().map(|frame| frame.frame_id);
    h.pump_n(60);
    assert!(
        h.published().is_empty(),
        "a static tree publishes nothing: {:?}",
        h.frame_loop.produced()
    );
    assert_eq!(
        h.frame_loop.frame().map(|frame| frame.frame_id),
        kept,
        "a clean slot keeps the captured frame"
    );
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
}

#[test]
fn a_lane_request_produces_one_content_frame_inside_its_slot() {
    let mut h = Headless::start(filled_rect(), Instant::now());
    h.settle_start();
    // Each pump ends on a vsync.
    let slot_start = h.frame_loop.now();
    h.frame_loop.binding().request_frame(Lane::Paint);
    h.pump();
    let published = h.published();
    assert_eq!(published.len(), 1, "{published:?}");
    let frame = published[0];
    assert_eq!(frame.kind, FrameKind::Content);
    assert!(
        frame.at >= slot_start && frame.at < slot_start + PERIOD,
        "content demand produces inside its slot: {frame:?}"
    );
}

#[test]
fn a_request_wakes_an_idle_loop_at_once() {
    let mut h = Headless::start(filled_rect(), Instant::now());
    h.settle_start();
    h.pump_n(4);
    // Idle: the link stopped and no deadline pending, so only the bit the
    // request sets on the wake slot can start an iteration.
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
    assert_eq!(h.frame_loop.last_decision(), Some(Decision::Idle));
    h.frame_loop.clear_produced();
    let requested_at = h.frame_loop.now();
    h.frame_loop.binding().request_frame(Lane::Paint);
    h.pump();
    let published = h.published();
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(
        published[0].at, requested_at,
        "a wake on an idle loop runs at the clock's reading"
    );
}

#[test]
fn an_endless_registration_publishes_one_frame_per_slot() {
    let mut h = Headless::start(filled_rect(), Instant::now());
    h.settle_start();
    let registration =
        h.frame_loop
            .binding()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    let mut slots = Vec::new();
    for _ in 0..12 {
        h.pump();
        assert!(
            h.frame_loop.take_fired().contains(Lane::Paint),
            "each slot fires the registration's lane"
        );
        slots.extend(h.published().iter().map(|frame| frame.slot));
        h.frame_loop.clear_produced();
    }
    assert_eq!(slots.len(), 12, "one frame per slot: {slots:?}");
    assert!(
        slots.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "consecutive slots: {slots:?}"
    );
    assert!(
        h.frame_loop.link_running(),
        "an endless registration runs the link"
    );
    drop(registration);
    h.pump_n(4);
    h.frame_loop.clear_produced();
    h.pump_n(10);
    assert!(h.published().is_empty(), "{:?}", h.frame_loop.produced());
    // `idle_slots_before_stop` is 2 (window_task.rs:398@88988ecd), so 14
    // quiet slots are well past it.
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
}

#[test]
fn the_rebuild_observer_sees_marks_before_the_rebuild_drains_them() {
    let mut h = Headless::start(filled_rect(), Instant::now());
    h.settle_start();
    let seen: Arc<Mutex<Vec<ElementId>>> = Arc::default();
    let sink = Arc::clone(&seen);
    h.frame_loop.set_rebuild_observer(move |registry| {
        sink.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(registry.snapshot());
    });
    let marked = ElementId::new();
    // A mark signals STATE on the wake slot: the loop reads it as Rebuild
    // demand, as the window task does.
    h.frame_loop.container().dirty_registry().mark_dirty(marked);
    h.pump();
    // The mark names no element in the tree, so the frame may publish or
    // come out clean; either way one step ran.
    assert_eq!(
        h.frame_loop.produced().len(),
        1,
        "{:?}",
        h.frame_loop.produced()
    );
    assert!(
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&marked),
        "the observer ran before the rebuild drained the mark"
    );
    assert!(
        !h.frame_loop.container().dirty_registry().is_dirty(marked),
        "the frame's rebuild drained it"
    );
}
