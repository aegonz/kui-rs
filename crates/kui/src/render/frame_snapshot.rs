//! Owned, `Send` snapshot of one frame's recorded render output.
//!
//! [`FrameSnapshot`] is the seam between UI-side primitive recording and
//! the renderer. Today the window task builds it on the UI thread and
//! immediately borrows slices back out of it for the existing damage and
//! GPU calls (behavior-identical). It is intentionally `Send` so a later
//! phase can hand it to a dedicated render thread over a channel without
//! reshaping the payload.

use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "metrics")]
use kui_frame::timings::FrameTimings;
use wgpu::PresentMode;

use crate::damage::FullDamageReason;
use crate::event::WindowGeometry;
use crate::layout::Size;
use crate::style::Color;

use super::layer::Layer;
use super::{BoundarySlice, Primitive, PrimitiveId};

/// The render-stage budget r at the 120 Hz reference period (ADR-047:
/// 2.0 ms at steady p99): a snapshot's `render_budget` until the window
/// task sets the frame's own.
pub(crate) const DEFAULT_RENDER_BUDGET: Duration = Duration::from_millis(2);

/// Window geometry queued to apply on the frame it rides with.
///
/// Carried on [`FrameSnapshot`] so the geometry decision travels with the
/// frame it belongs to. Since Phase 2 the render thread (which owns the
/// [`Compositor`][crate::graphics::Compositor]) resizes the GPU surface
/// from this field before compositing the frame; the UI thread no longer
/// touches the surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingWindowGeometry {
    /// Target window geometry (logical size + scale factor).
    pub geometry: WindowGeometry,
    /// Why the resize forces full damage on the applying frame.
    pub damage_reason: FullDamageReason,
}

impl PendingWindowGeometry {
    /// Pair a target geometry with the damage reason it forces.
    #[inline]
    pub fn new(geometry: WindowGeometry, damage_reason: FullDamageReason) -> Self {
        Self {
            geometry,
            damage_reason,
        }
    }
}

/// Owned snapshot of one rendered frame.
///
/// Owns the recorded primitive stream and its metadata. On the recycled
/// produce path the buffers are the recording context's own, moved in
/// whole (audit C-017) rather than cloned element by element. A borrowed
/// [`RecordedPrimitives`](super::RecordedPrimitives) can be
/// reconstructed from the `Vec` fields for the damage and GPU paths.
#[derive(Debug)]
pub struct FrameSnapshot {
    /// Monotonic per-window frame counter for this snapshot.
    pub frame_id: u64,
    /// Logical window size this frame was recorded against.
    pub viewport: Size,
    /// Display scale factor for logical → physical conversion.
    pub scale_factor: f64,
    /// Flat primitive stream for GPU rendering.
    pub primitives: Vec<Primitive>,
    /// Stable ids matching `primitives` 1:1.
    pub primitive_ids: Vec<PrimitiveId>,
    /// Per-`RepaintBoundary` slice annotations into `primitives`.
    pub boundary_slices: Vec<BoundarySlice>,
    /// Assembled layer tree, `Some` when a boundary submitted a layer.
    pub layer_root: Option<Arc<Layer>>,
    /// Surface resize to apply on the render thread before this frame, if
    /// any. The render thread calls
    /// [`Compositor::resize`][crate::graphics::Compositor::resize], which
    /// also forces full damage for the new viewport.
    pub pending_geometry: Option<PendingWindowGeometry>,
    /// Forces full damage for `viewport` on the render thread before this
    /// frame, for full-repaint causes that are *not* a resize — currently
    /// only un-occlusion (the swap-chain back buffer is stale). `None` for
    /// ordinary incremental frames. Redundant when `pending_geometry` is
    /// `Some` (resize already forces full damage), so the UI thread only
    /// sets one of the two; a latest-wins fold in the frame mailbox can
    /// still combine both onto one snapshot, in which case the render
    /// thread's resize path wins and subsumes the forced damage.
    pub force_full_damage: Option<FullDamageReason>,
    /// The window's new background, if it changed for this frame
    /// (`WindowHandle::set_background`): the render thread clears to it
    /// from this frame on. It rides only with `force_full_damage`, which the
    /// render thread then keeps also when a resize rides the frame, and it
    /// is applied inside that branch, so a frame without it pays nothing.
    pub background: Option<Color>,
    /// Present-mode change to apply on the render thread before this frame,
    /// if any. Nothing in the product sets it since F-65 (the present mode
    /// no longer depends on the display); tests do. `None` leaves the
    /// surface's mode unchanged.
    pub present_mode: Option<PresentMode>,
    /// The render-stage budget r(T) of the display's native period
    /// (`FrameInfo::native_period`, not the link's cadence), which bounds
    /// optional render-thread work such as boundary population (V1-D18).
    /// The window task sets it at publish; it is frame content, not a
    /// rider.
    pub render_budget: Duration,
    /// The refresh the frame aims at (`FrameInfo::target`), which the
    /// render thread measures the frame's presented time against; `None`
    /// on a snapshot no frame step produced. Frame content, set at publish.
    pub target: Option<Instant>,
    /// The frame's deadline V(k+1) − m (`FrameInfo::deadline`), with the
    /// latch reserve m it was scheduled with: the learned reserve (L5)
    /// reads a miss against it. Frame content, set at publish.
    pub deadline: Option<Instant>,
    /// The display's native period T (`FrameInfo::native_period`), which
    /// the display depth counts refreshes of; zero when unknown.
    pub native_period: Duration,
    /// When this frame's render stage began, as the render thread reckons
    /// it: the end of its selection moved back by its check's own time, so
    /// the stage holds the check but neither the rider configure nor the
    /// acquire wait, which fall outside the timed check and before the end
    /// of the selection (A9). `render_budget` runs from it (PF-15), as the
    /// frame's render cost does. The render thread sets it after the
    /// acquire, on a frame whose composite changes the screen; it is `None`
    /// on a snapshot no render thread is about to render, and a renderer
    /// that is handed `None` runs the budget from its own frame start.
    ///
    /// A frame taken with a rider still on it (after the late-rider rounds)
    /// configures inside its check, so the configure counts against the
    /// budget. When the loop took it after the acquire, that configure
    /// drops the held drawable and its present acquires again: the wait
    /// follows this instant, so it counts too. Such a frame has that much
    /// less of the budget left for the optional work.
    pub render_started_at: Option<Instant>,
    /// Monotonic timestamp captured immediately before the producer publishes
    /// this snapshot into the render-thread mailbox.
    ///
    /// This is frame content, not a foldable one-shot surface mutation: a
    /// latest-wins overwrite retains the surviving frame's own timestamp and
    /// clears the displaced shell before recycling it. The field itself is
    /// absent when the `metrics` feature is disabled, preserving the shipping
    /// snapshot layout and publish hot path.
    #[cfg(feature = "metrics")]
    pub published_at: Option<Instant>,
    /// Per-frame stage stamps (KUI v2 V0 instrumentation). The producer
    /// fills the UI stages and the render thread the render stages. The
    /// frame's terminal owner (the render loop, or `RenderThread::publish`
    /// for an overwrite) commits the record to the window's FrameTimings
    /// ring and resets it before the shell is recycled. It is not a rider:
    /// a latest-wins overwrite keeps it on its own frame.
    #[cfg(feature = "metrics")]
    pub timings: FrameTimings,
    /// The late latch's figures for earlier frames: the previous
    /// published frame's u, measured once its publish returned, and the GPU
    /// term of each frame the latch joined since then. This frame's
    /// terminal commit sets them on those frames' records under the lock it
    /// holds already.
    #[cfg(feature = "metrics")]
    pub latch_carry: kui_frame::timings::LatchCarry,
}

impl FrameSnapshot {
    /// Build a snapshot carrying only the recorded-output fields, with the
    /// window-level fields (`frame_id`, `viewport`, `scale_factor`,
    /// `pending_geometry`, `force_full_damage`, `present_mode`,
    /// `render_budget`, `target`, `deadline`, `native_period`, `render_started_at`,
    /// `published_at`, `timings`) at
    /// defaults. The producing container fills the
    /// recorded output; the window task and render-thread producer overwrite
    /// the window-level fields they own.
    #[inline]
    pub fn from_recording(
        primitives: Vec<Primitive>,
        primitive_ids: Vec<PrimitiveId>,
        boundary_slices: Vec<BoundarySlice>,
        layer_root: Option<Arc<Layer>>,
    ) -> Self {
        Self {
            frame_id: 0,
            viewport: Size::ZERO,
            scale_factor: 1.0,
            primitives,
            primitive_ids,
            boundary_slices,
            layer_root,
            pending_geometry: None,
            force_full_damage: None,
            background: None,
            present_mode: None,
            render_budget: DEFAULT_RENDER_BUDGET,
            target: None,
            deadline: None,
            native_period: Duration::ZERO,
            render_started_at: None,
            #[cfg(feature = "metrics")]
            published_at: None,
            #[cfg(feature = "metrics")]
            timings: FrameTimings::default(),
            #[cfg(feature = "metrics")]
            latch_carry: kui_frame::timings::LatchCarry::default(),
        }
    }

    /// Refill this snapshot by TAKING a fresh recording's buffers whole
    /// (audit C-017): the caller's buffers are swapped in and the shell's
    /// spent buffers are left in their place for the caller to record
    /// into next frame. Replaces the audit-C7 `clear()` + extend refill,
    /// which still deep-cloned every primitive per produced frame —
    /// recursive for `Primitive::Group` children (every clipped
    /// subtree), so a fresh children `Vec` was allocated per group per
    /// frame even on fully cache-hit frames. The swap allocates nothing
    /// and clones nothing; the previous frame's elements still drop on
    /// the producing thread — now at the next recording's `clear()`
    /// instead of here. All window-level fields are reset to the same
    /// defaults as [`Self::from_recording`]; the recycling pool
    /// guarantees the shell arrives rider-clean (and the reset below
    /// re-establishes it regardless).
    pub fn reuse_taking_recording(
        &mut self,
        primitives: &mut Vec<Primitive>,
        primitive_ids: &mut Vec<PrimitiveId>,
        boundary_slices: &mut Vec<BoundarySlice>,
        layer_root: Option<Arc<Layer>>,
    ) {
        std::mem::swap(&mut self.primitives, primitives);
        std::mem::swap(&mut self.primitive_ids, primitive_ids);
        std::mem::swap(&mut self.boundary_slices, boundary_slices);
        self.layer_root = layer_root;
        self.frame_id = 0;
        self.viewport = Size::ZERO;
        self.scale_factor = 1.0;
        self.pending_geometry = None;
        self.force_full_damage = None;
        self.background = None;
        self.present_mode = None;
        self.render_budget = DEFAULT_RENDER_BUDGET;
        self.target = None;
        self.deadline = None;
        self.native_period = Duration::ZERO;
        self.render_started_at = None;
        #[cfg(feature = "metrics")]
        {
            self.published_at = None;
            self.timings = FrameTimings::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_snapshot_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<FrameSnapshot>();
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn reused_snapshot_shell_clears_publish_timestamp() {
        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        snapshot.published_at = Some(Instant::now());

        snapshot.reuse_taking_recording(&mut vec![], &mut vec![], &mut vec![], None);

        assert!(
            snapshot.published_at.is_none(),
            "a recycled shell must not attribute a prior frame's publish time"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn reused_snapshot_shell_clears_frame_timings() {
        use kui_frame::timings::{FrameStage, FrameTimings};

        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        snapshot.timings = FrameTimings::new(9);
        snapshot
            .timings
            .set_stamp(FrameStage::Recorded, Instant::now());

        snapshot.reuse_taking_recording(&mut vec![], &mut vec![], &mut vec![], None);

        assert_eq!(
            snapshot.timings,
            FrameTimings::default(),
            "a recycled shell must not attribute a prior frame's stamps"
        );
    }

    /// `kui-frame` keeps the 120 Hz budgets private and scales them by the
    /// period. The default here must be its render budget at the reference
    /// period, or a snapshot the window task has not stamped would bound
    /// population by a different r than a stamped 120 Hz frame.
    #[test]
    fn the_default_render_budget_is_the_stage_budget_at_the_reference_period() {
        assert_eq!(
            DEFAULT_RENDER_BUDGET,
            kui_frame::StageBudgets::for_period(
                kui_frame::REFERENCE_PERIOD,
                kui_frame::LATCH_RESERVE
            )
            .render
        );
    }

    /// PF-15: the render thread stamps the take on the snapshot it presents.
    /// A shell that comes back through the pool must not carry the instant
    /// into a frame nobody has taken yet.
    #[test]
    fn a_snapshot_has_no_render_stage_start_until_it_is_taken_and_a_reused_shell_clears_it() {
        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        assert_eq!(snapshot.render_started_at, None);
        snapshot.render_started_at = Some(Instant::now());
        snapshot.reuse_taking_recording(&mut vec![], &mut vec![], &mut vec![], None);
        assert_eq!(snapshot.render_started_at, None);
    }

    #[test]
    fn a_reused_shell_forgets_its_frames_target_and_period() {
        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        assert_eq!(snapshot.target, None);
        assert_eq!(snapshot.native_period, Duration::ZERO);
        snapshot.target = Some(Instant::now());
        snapshot.native_period = Duration::from_nanos(8_333_333);
        snapshot.reuse_taking_recording(&mut vec![], &mut vec![], &mut vec![], None);
        assert_eq!(snapshot.target, None);
        assert_eq!(snapshot.native_period, Duration::ZERO);
    }

    #[test]
    fn a_snapshot_starts_at_the_120_hz_render_budget_and_a_reused_shell_resets_it() {
        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        assert_eq!(snapshot.render_budget, DEFAULT_RENDER_BUDGET);
        snapshot.render_budget = std::time::Duration::from_nanos(728_204);
        snapshot.reuse_taking_recording(&mut vec![], &mut vec![], &mut vec![], None);
        assert_eq!(snapshot.render_budget, DEFAULT_RENDER_BUDGET);
    }
}
