//! B3 and B4's scrub track (`workloads.md` §5 B3-B4).
//!
//! The density tape over the replay range, the playhead and thumb, the drag
//! that previews and commits seeks, and the check that every chart of the
//! group painted the publication the track painted.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui::component::{
    BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventInvalidation, EventOutcome,
    InputEvent, LayoutCtx, Lifecycle, View,
};
use kui::frame::{Activity, ControlFlow, Lane};
use kui::input::MouseButton;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::RenderContext;
use kui::scheduler::FrameRegistration;
use kui::style::{Color, Stroke, TextStyle};

use super::replay::{NS_PER_S, RANGE_NS, ReplayGroup, SeekSink, prints_before};
use crate::workload::{WorkloadCounters, bump};

/// The track's height in points.
pub const TRACK_HEIGHT: f32 = 48.0;
/// The lane's inset from each side, in points.
pub const TRACK_INSET: f32 = 8.0;
/// Tape columns per point: one per device pixel at scale 2.
pub const COLUMNS_PER_POINT: f32 = 2.0;
/// Most tape columns: with the fixed five, `WL:212`'s 3,001 primitives.
pub const MAX_COLUMNS: usize = 2_996;
/// Primitives besides the columns: lane, playhead, thumb, tier, readout.
pub const FIXED_PRIMITIVES: usize = 5;
/// The eight density tiers, finest first (`WL:458`).
pub const TIERS_NS: [u64; 8] = [
    1_000_000,
    10_000_000,
    100_000_000,
    NS_PER_S,
    10 * NS_PER_S,
    60 * NS_PER_S,
    300 * NS_PER_S,
    1_800 * NS_PER_S,
];
const TIER_LABELS: [&str; 8] = [
    "1 ms", "10 ms", "100 ms", "1 s", "10 s", "1 min", "5 min", "30 min",
];
const LANE_TOP: f32 = 4.0;
const READOUT_HEIGHT: f32 = 16.0;
const THUMB_WIDTH: f32 = 6.0;
/// Peak prints per second on the tape (the burst segment).
const PEAK_RATE: f64 = 2_000.0;

/// The lane of a track of `size`, in local coordinates.
pub fn lane(size: Size) -> Rect {
    Rect::from_xywh(
        TRACK_INSET,
        LANE_TOP,
        2.0f32.mul_add(-TRACK_INSET, size.width).max(1.0),
        (size.height - LANE_TOP - READOUT_HEIGHT).max(1.0),
    )
}

/// The playhead under local `x` on `lane`, clamped to the range.
pub fn cursor_at(lane: Rect, x: f32) -> u64 {
    let fraction = f64::from(((x - lane.origin.x) / lane.size.width).clamp(0.0, 1.0));
    (fraction * RANGE_NS as f64).round() as u64
}

/// Local `x` of `cursor_ns` on `lane`.
pub fn x_of(lane: Rect, cursor_ns: u64) -> f32 {
    let fraction = cursor_ns.min(RANGE_NS) as f64 / RANGE_NS as f64;
    lane.size.width.mul_add(fraction as f32, lane.origin.x)
}

/// Window point of drag step `step` of `steps` across a track at window
/// bounds `track`, at the lane's middle height.
///
/// The lane's left end comes first, and each later step is a `steps`-th of
/// the lane further. The last step stops one such step short of the right
/// end, so a drag released there commits a playhead with tape still ahead
/// of it to play.
pub fn track_point(track: Rect, step: u64, steps: u64) -> (f32, f32) {
    let lane = lane(track.size);
    let steps = steps.max(1);
    let fraction = step.min(steps - 1) as f32 / steps as f32;
    (
        track.origin.x + lane.size.width.mul_add(fraction, lane.origin.x),
        track.origin.y + lane.size.height.mul_add(0.5, lane.origin.y),
    )
}

fn tier_index(cursor_ns: u64) -> usize {
    let band =
        u128::from(cursor_ns.min(RANGE_NS - 1)) * TIERS_NS.len() as u128 / u128::from(RANGE_NS);
    usize::try_from(band)
        .unwrap_or(TIERS_NS.len() - 1)
        .min(TIERS_NS.len() - 1)
}

/// The density tier at `cursor_ns`: eight equal bands, finest first.
pub fn tier_at(cursor_ns: u64) -> u64 {
    TIERS_NS[tier_index(cursor_ns)]
}

fn readout(cursor_ns: u64) -> String {
    let ms = cursor_ns / 1_000_000;
    format!(
        "{}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1_000 % 60,
        ms % 1_000
    )
}

/// Paint the tape with the playhead at `cursor_ns`: one column per device
/// pixel (at most [`MAX_COLUMNS`]) plus [`FIXED_PRIMITIVES`]; returns the count.
pub fn paint_tape(ctx: &mut RenderContext, lane: Rect, cursor_ns: u64) -> usize {
    let columns = ((lane.size.width * COLUMNS_PER_POINT) as usize).clamp(1, MAX_COLUMNS);
    let span = RANGE_NS / columns as u64;
    let peak = span as f64 * PEAK_RATE / NS_PER_S as f64;
    let width = lane.size.width / columns as f32;
    ctx.fill_rect(lane, Color::rgb(0x11, 0x18, 0x22));
    let fill = Color::rgba(0x89, 0xb4, 0xfa, 0x99);
    let mut before = 0;
    for column in 0..columns {
        let end = span * (column as u64 + 1);
        let after = prints_before(end - end % tier_at(end));
        let share = (after.saturating_sub(before) as f64 / peak).min(1.0) as f32;
        let height = (lane.size.height * share).max(1.0);
        ctx.fill_rect(
            Rect::from_xywh(
                width.mul_add(column as f32, lane.origin.x),
                lane.bottom() - height,
                width,
                height,
            ),
            fill,
        );
        before = before.max(after);
    }
    let x = x_of(lane, cursor_ns);
    let accent = Color::rgb(0xf3, 0x8b, 0xa8);
    ctx.draw_line(
        Point::new(x, lane.origin.y),
        Point::new(x, lane.bottom()),
        Stroke::new(accent, 1.0),
    );
    ctx.fill_rect(
        Rect::from_xywh(
            THUMB_WIDTH.mul_add(-0.5, x),
            lane.bottom(),
            THUMB_WIDTH,
            6.0,
        ),
        accent,
    );
    let style = TextStyle::new()
        .font_size(11.0)
        .color(Color::rgb(0x9c, 0xa3, 0xaf));
    let label_y = lane.bottom() + 4.0;
    ctx.draw_text(
        TIER_LABELS[tier_index(cursor_ns)],
        Point::new(lane.origin.x, label_y),
        &style,
    );
    ctx.draw_text(
        &readout(cursor_ns),
        Point::new(lane.right() - 90.0, label_y),
        &style,
    );
    columns + FIXED_PRIMITIVES
}

/// B3 and B4's scrub track.
#[derive(Clone)]
pub struct ScrubTrack {
    group: Arc<ReplayGroup>,
    sink: Arc<dyn SeekSink>,
    marks: Arc<[Arc<AtomicU64>]>,
    counters: Arc<WorkloadCounters>,
}

impl ScrubTrack {
    /// A track over `group` that sends drags to `sink` and checks the
    /// charts whose `rendered_mark`s are `marks`.
    pub fn new(
        group: Arc<ReplayGroup>,
        sink: Arc<dyn SeekSink>,
        marks: Vec<Arc<AtomicU64>>,
        counters: Arc<WorkloadCounters>,
    ) -> Self {
        Self {
            group,
            sink,
            marks: marks.into(),
            counters,
        }
    }
}

impl View for ScrubTrack {
    type Element = ScrubTrackElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ScrubTrackElement {
            id: ElementId::new(),
            track: self.clone(),
            drag: None,
            wake: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        // The element paints and checks what its latest track describes: the
        // group, the sink its drag feeds, the marks and the counters.
        let changed = !Arc::ptr_eq(&element.track.group, &self.group)
            || !Arc::ptr_eq(&element.track.sink, &self.sink)
            || !Arc::ptr_eq(&element.track.marks, &self.marks)
            || !Arc::ptr_eq(&element.track.counters, &self.counters);
        if changed {
            element.track = self.clone();
            element.dirty.mark_paint();
        }
        changed
    }
}

/// Element of [`ScrubTrack`].
pub struct ScrubTrackElement {
    id: ElementId,
    track: ScrubTrack,
    /// The thumb's last previewed playhead while a drag holds the pointer.
    drag: Option<u64>,
    wake: Option<FrameRegistration>,
    dirty: DirtyFlags,
}

impl ScrubTrackElement {
    fn cursor(bounds: Rect, x: f32) -> u64 {
        cursor_at(lane(bounds.size), x - bounds.origin.x)
    }

    fn check_group(&self, seq: u64) {
        bump(&self.track.counters.group_frames, 1);
        let consistent = self
            .track
            .marks
            .iter()
            .all(|mark| mark.load(Ordering::Acquire) == seq);
        if consistent {
            bump(&self.track.counters.group_consistent_frames, 1);
        }
    }
}

impl Element for ScrubTrackElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            0.0
        };
        constraints.constrain(Size::new(width, TRACK_HEIGHT))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let latest = self.track.group.latest();
        paint_tape(ctx, lane(size), latest.cursor_ns);
        self.check_group(latest.seq);
    }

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

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl EventHandler for ScrubTrackElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x,
                ..
            } => {
                let cursor = Self::cursor(bounds, *x);
                self.drag = Some(cursor);
                self.track.sink.preview(cursor);
                EventOutcome::capture_current(ctx).with_invalidation(EventInvalidation::PAINT)
            }
            InputEvent::MouseMoved { x, .. } if self.drag.is_some() => {
                let cursor = Self::cursor(bounds, *x);
                self.drag = Some(cursor);
                self.track.sink.preview(cursor);
                EventOutcome::redraw()
            }
            // kui ends a capture on any button's release, so the drag commits
            // with it rather than waiting for the left button.
            InputEvent::MouseButton {
                pressed: false, x, ..
            } if self.drag.is_some() => {
                self.drag = None;
                self.track.sink.commit(Self::cursor(bounds, *x));
                EventOutcome::release().with_invalidation(EventInvalidation::PAINT)
            }
            // The host also ends a capture without a release (a window blur).
            // The drag commits where the thumb stands, so the sink is not left
            // mid-preview and a later hover previews nothing.
            InputEvent::PointerCaptureLost { .. } => {
                if let Some(cursor) = self.drag.take() {
                    self.track.sink.commit(cursor);
                }
                EventOutcome::handled()
            }
            _ => EventOutcome::ignored(),
        }
    }
}

impl Lifecycle for ScrubTrackElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        // The group check runs every frame, like the charts' forming wake.
        self.wake = Some(
            ctx.on_frame(Lane::Paint, Activity::Essential, |_| ControlFlow::Continue)
                .endless(),
        );
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.wake = None;
    }
}

#[cfg(test)]
mod tests {
    use kui::component::EventTimestamp;
    use kui::environment::Environment;
    use kui::input::Modifiers;
    use kui_test::Harness;
    use parking_lot::Mutex;

    use super::*;
    use crate::probe::{move_pointer, press_at};
    use crate::workload::read;

    #[derive(Default)]
    struct Sink(Mutex<Vec<(bool, u64)>>);

    impl SeekSink for Sink {
        fn preview(&self, cursor_ns: u64) {
            self.0.lock().push((false, cursor_ns));
        }

        fn commit(&self, cursor_ns: u64) {
            self.0.lock().push((true, cursor_ns));
        }
    }

    struct Rig {
        track: ScrubTrack,
        group: Arc<ReplayGroup>,
        sink: Arc<Sink>,
        counters: Arc<WorkloadCounters>,
    }

    fn rig(marks: Vec<Arc<AtomicU64>>) -> Rig {
        let group = ReplayGroup::new();
        let sink = Arc::new(Sink::default());
        let counters = Arc::new(WorkloadCounters::default());
        let track = ScrubTrack::new(
            Arc::clone(&group),
            Arc::clone(&sink) as Arc<dyn SeekSink>,
            marks,
            Arc::clone(&counters),
        );
        Rig {
            track,
            group,
            sink,
            counters,
        }
    }

    fn harness(track: ScrubTrack) -> Harness {
        let mut harness = Harness::builder()
            .size(616.0, TRACK_HEIGHT)
            .build(move || Box::new(track.clone()));
        harness.pump_until_idle();
        harness
    }

    #[test]
    fn the_lane_maps_onto_the_range() {
        let lane = lane(Size::new(616.0, TRACK_HEIGHT));
        assert_eq!(lane, Rect::from_xywh(8.0, 4.0, 600.0, 28.0));
        assert_eq!(cursor_at(lane, 0.0), 0);
        assert_eq!(cursor_at(lane, 308.0), RANGE_NS / 2);
        assert_eq!(cursor_at(lane, 999.0), RANGE_NS);
        assert!((x_of(lane, RANGE_NS / 2) - 308.0).abs() < 1e-3);
        let track = Rect::from_xywh(0.0, 900.0, 616.0, TRACK_HEIGHT);
        assert_eq!(track_point(track, 0, 120), (8.0, 918.0));
        assert_eq!(
            track_point(track, 119, 120),
            (603.0, 918.0),
            "one step short of the right end"
        );
    }

    #[test]
    fn a_drag_across_the_range_crosses_all_eight_tiers() {
        let mut seen: Vec<u64> = (0..=120)
            .map(|step| tier_at(RANGE_NS / 120 * step))
            .collect();
        seen.dedup();
        assert_eq!(seen, TIERS_NS);
        assert_eq!(tier_at(RANGE_NS), 1_800 * NS_PER_S);
    }

    #[test]
    fn the_tape_paints_a_column_per_device_pixel_plus_five() {
        let mut ctx = RenderContext::new();
        let painted = paint_tape(
            &mut ctx,
            Rect::from_xywh(8.0, 4.0, 1_496.0, 28.0),
            RANGE_NS / 3,
        );
        assert_eq!(painted, 2_992 + FIXED_PRIMITIVES);
        assert_eq!(ctx.primitive_count(), painted);
        let mut wide = RenderContext::new();
        let capped = paint_tape(&mut wide, Rect::from_xywh(0.0, 0.0, 4_000.0, 28.0), 0);
        assert_eq!(capped, 3_001, "WL:212");
    }

    #[test]
    fn a_drag_previews_every_move_and_commits_on_release() {
        let rig = rig(Vec::new());
        let mut harness = harness(rig.track.clone());
        press_at(&mut harness, true, 8.0, 18.0);
        move_pointer(&mut harness, 308.0, 18.0);
        press_at(&mut harness, false, 608.0, 18.0);
        move_pointer(&mut harness, 100.0, 18.0);
        assert_eq!(
            *rig.sink.0.lock(),
            vec![(false, 0), (false, RANGE_NS / 2), (true, RANGE_NS)],
            "no preview after the release"
        );
    }

    #[test]
    fn the_group_check_counts_frames_whose_charts_painted_the_tracks_publication() {
        let marks = vec![Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))];
        let rig = rig(marks.clone());
        let mut harness = harness(rig.track.clone());
        let frames = read(&rig.counters.group_frames);
        let consistent = read(&rig.counters.group_consistent_frames);
        harness.pump();
        assert_eq!(read(&rig.counters.group_frames) - frames, 1);
        assert_eq!(read(&rig.counters.group_consistent_frames) - consistent, 1);
        rig.group.publish_data();
        marks[0].store(1, Ordering::Release);
        harness.pump();
        assert_eq!(read(&rig.counters.group_frames) - frames, 2);
        assert_eq!(
            read(&rig.counters.group_consistent_frames) - consistent,
            1,
            "one chart is a publication behind"
        );
    }

    #[test]
    fn any_button_release_commits_the_drag_with_its_capture() {
        let rig = rig(Vec::new());
        let mut harness = harness(rig.track.clone());
        press_at(&mut harness, true, 8.0, 18.0);
        for pressed in [true, false] {
            let _ = harness
                .container_mut()
                .handle_input_outcome(InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed,
                    modifiers: Modifiers::empty(),
                    x: 308.0,
                    y: 18.0,
                    timestamp: EventTimestamp::now(),
                });
        }
        assert_eq!(
            harness.container().interaction_state().captured(),
            None,
            "kui releases a capture on any button's release"
        );
        move_pointer(&mut harness, 100.0, 18.0);
        assert_eq!(
            *rig.sink.0.lock(),
            vec![(false, 0), (true, RANGE_NS / 2)],
            "the release commits, and a hover after it previews nothing"
        );
    }

    #[test]
    fn losing_the_capture_commits_the_drag_where_the_thumb_stands() {
        let rig = rig(Vec::new());
        let mut harness = harness(rig.track.clone());
        press_at(&mut harness, true, 8.0, 18.0);
        move_pointer(&mut harness, 308.0, 18.0);
        let _ = harness
            .container_mut()
            .handle_input_outcome(InputEvent::WindowFocusLost {
                timestamp: EventTimestamp::now(),
            });
        move_pointer(&mut harness, 100.0, 18.0);
        assert_eq!(
            *rig.sink.0.lock(),
            vec![(false, 0), (false, RANGE_NS / 2), (true, RANGE_NS / 2)],
            "the blur commits the last preview, and a hover after it previews nothing"
        );
    }

    #[test]
    fn a_rebuild_takes_every_field_of_the_new_track() {
        let old = rig(Vec::new());
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);
        let mut element = old.track.build(&mut ctx);
        let mark = Arc::new(AtomicU64::new(2));
        let next = rig(vec![Arc::clone(&mark)]);
        next.group.publish_data();
        next.group.publish_data();
        assert!(
            next.track.rebuild(&mut element, &mut ctx),
            "a new group, sink, marks and counters"
        );
        element.render(&mut RenderContext::new(), Size::new(616.0, TRACK_HEIGHT));
        assert_eq!(
            read(&old.counters.group_frames),
            0,
            "the old counters saw nothing"
        );
        assert_eq!(read(&next.counters.group_frames), 1);
        assert_eq!(
            read(&next.counters.group_consistent_frames),
            1,
            "the new group's publication against the new mark"
        );
        assert!(Arc::ptr_eq(&element.track.sink, &next.track.sink));
        assert!(
            !next.track.clone().rebuild(&mut element, &mut ctx),
            "the same track again changes nothing"
        );
        let variants = [
            ScrubTrack {
                group: ReplayGroup::new(),
                ..next.track.clone()
            },
            ScrubTrack {
                sink: Arc::new(Sink::default()),
                ..next.track.clone()
            },
            ScrubTrack {
                marks: vec![Arc::clone(&mark)].into(),
                ..next.track.clone()
            },
            ScrubTrack {
                counters: Arc::new(WorkloadCounters::default()),
                ..next.track.clone()
            },
        ];
        for (index, variant) in variants.iter().enumerate() {
            let mut element = next.track.build(&mut ctx);
            assert!(
                variant.rebuild(&mut element, &mut ctx),
                "variant {index} changes one field"
            );
        }
    }
}
