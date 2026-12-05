//! A UI core that draws nothing: the window loop's stand-in for tests and
//! for the host's own workloads (`testing`).
//!
//! It answers every event as a change and builds every frame it is asked
//! for, so each produced frame is presented. It counts what the loop asked
//! of it, and allocates nothing after it is made.

use std::time::{Duration, Instant};

use kui_frame::timings::{FrameTimings, RenderOutcome};
use kui_frame::{ControlFlow, PaceReading, PaceStart, Pacer, SlotOutcome};

use super::window_loop::{BuildOutcome, FrameContext, PaceNote, UiCore};
use crate::event::WindowEvent;

/// A core that draws nothing and counts what the loop asked of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StubCore {
    events: u64,
    built: u64,
    ingests: u64,
    encoded: u64,
    submitted: u64,
    presented_calls: u64,
    skipped: u64,
    replanned: u64,
    grid_resets: u64,
    last_grid_lead: Option<Duration>,
    last_presented: Option<(u64, Option<Instant>)>,
    last_pace: Option<PaceStart>,
    last_link_target: Option<u64>,
    last_note: Option<(Option<u64>, PaceNote)>,
    /// Whether [`UiCore::paced`] keeps a [`PaceNote`] (a scan of the
    /// pacer's state the product's core does not make).
    notes: bool,
    next_wake: ControlFlow,
    clean: bool,
    render_outcome: Option<RenderOutcome>,
    finished: bool,
}

impl Default for StubCore {
    fn default() -> Self {
        Self::new()
    }
}

impl StubCore {
    /// A core with nothing counted, which asks for no frame of its own.
    pub const fn new() -> Self {
        Self {
            events: 0,
            built: 0,
            ingests: 0,
            encoded: 0,
            submitted: 0,
            presented_calls: 0,
            skipped: 0,
            replanned: 0,
            grid_resets: 0,
            last_grid_lead: None,
            last_presented: None,
            last_pace: None,
            last_link_target: None,
            last_note: None,
            notes: true,
            next_wake: ControlFlow::Break,
            clean: false,
            render_outcome: None,
            finished: false,
        }
    }

    /// This core, keeping no [`PaceNote`] after a paced reading, as the
    /// product's core keeps none (the host's paced timing workloads).
    #[must_use]
    pub const fn without_pace_notes(mut self) -> Self {
        self.notes = false;
        self
    }

    /// Build every frame clean (`true`): it shows nothing new, so the loop
    /// presents nothing.
    pub const fn set_clean(&mut self, clean: bool) {
        self.clean = clean;
    }

    /// Report `outcome` from [`UiCore::build`] into [`FrameTimings::render_outcome`].
    pub const fn set_render_outcome(&mut self, outcome: Option<RenderOutcome>) {
        self.render_outcome = outcome;
    }

    /// Ask for frames of the core's own accord: `Continue` for one every
    /// slot (an animation), `WaitUntil(t)` for one at `t`.
    pub const fn set_next_wake(&mut self, flow: ControlFlow) {
        self.next_wake = flow;
    }

    /// Window events delivered.
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Frames built.
    pub const fn built(&self) -> u64 {
        self.built
    }

    /// Ingest-only steps while covered.
    pub const fn ingests(&self) -> u64 {
        self.ingests
    }

    /// Frames encoded onto a drawable.
    pub const fn encoded(&self) -> u64 {
        self.encoded
    }

    /// GPU submission indices delivered via [`UiCore::submitted`].
    pub const fn submitted(&self) -> u64 {
        self.submitted
    }

    /// Present calls that returned.
    pub const fn presented_calls(&self) -> u64 {
        self.presented_calls
    }

    /// Frames built but not presented.
    pub const fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Paced frames the pacer moved after their build (pacing rule 7).
    pub const fn replanned(&self) -> u64 {
        self.replanned
    }

    /// The loop's [`UiCore::grid_reset`]s so far.
    pub const fn grid_resets(&self) -> u64 {
        self.grid_resets
    }

    /// The lead the newest [`UiCore::grid_reset`] gave.
    pub const fn last_grid_lead(&self) -> Option<Duration> {
        self.last_grid_lead
    }

    /// The newest presented reading: its frame and its time.
    pub const fn last_presented(&self) -> Option<(u64, Option<Instant>)> {
        self.last_presented
    }

    /// The newest frame's pacer plan (the moved one, if the pacer moved
    /// it), `None` on the scheduler's slots.
    pub const fn last_pace(&self) -> Option<PaceStart> {
        self.last_pace
    }

    /// The newest presented call's link target, as its timing record holds
    /// it (`FrameTimings::link_target`).
    pub const fn last_link_target(&self) -> Option<u64> {
        self.last_link_target
    }

    /// The newest pacer note and the frame it read (`None`: the loop's
    /// end).
    pub const fn last_note(&self) -> Option<(Option<u64>, PaceNote)> {
        self.last_note
    }

    /// Whether the loop ended.
    pub const fn finished(&self) -> bool {
        self.finished
    }
}

impl<T> UiCore<T> for StubCore {
    fn event(&mut self, _event: &WindowEvent, _now: Instant) -> bool {
        self.events += 1;
        true
    }

    fn next_wake(&mut self, _now: Instant) -> ControlFlow {
        self.next_wake
    }

    fn grid_reset(&mut self, lead: Duration) {
        self.grid_resets += 1;
        self.last_grid_lead = Some(lead);
    }

    fn build(&mut self, frame: &FrameContext) -> BuildOutcome {
        self.built += 1;
        self.last_pace = frame.pace;
        BuildOutcome::new(!self.clean, self.render_outcome)
    }

    fn ingest(&mut self, _now: Instant) {
        self.ingests += 1;
    }

    fn encode(&mut self, _target: &mut T) {
        self.encoded += 1;
    }

    fn submitted(&mut self, _frame_id: u64, _index: wgpu::SubmissionIndex) {
        self.submitted += 1;
    }

    fn presented_call(&mut self, record: &FrameTimings) {
        self.presented_calls += 1;
        self.last_link_target = Some(record.link_target);
    }

    fn presented(&mut self, frame_id: u64, at: Option<Instant>) {
        self.last_presented = Some((frame_id, at));
    }

    fn skipped(&mut self, _frame_id: u64, _outcome: SlotOutcome) {
        self.skipped += 1;
    }

    fn replanned(&mut self, _frame_id: u64, pace: PaceStart) {
        self.replanned += 1;
        self.last_pace = Some(pace);
    }

    fn paced(&mut self, frame_id: Option<u64>, pacer: &Pacer, reading: Option<PaceReading>) {
        if self.notes {
            self.last_note = Some((frame_id, PaceNote::of(pacer, reading)));
        }
    }

    fn finish(&mut self) {
        self.finished = true;
    }
}
