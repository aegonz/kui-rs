//! GPU compositor: submits a [`FrameSnapshot`] to a surface for present.
//!
//! [`Compositor`] owns the GPU [`WindowSurface`] and the three damage
//! trackers, and consumes ONLY a [`FrameSnapshot`] — it holds no reference
//! to the component tree or [`ViewContainer`][crate::view_host::ViewContainer].
//! This is the unit a later phase moves to a dedicated render thread; for
//! now it runs inline on the window task and behaves identically to the
//! previous in-line damage + render block.

use crate::damage::{DamageRegion, FullDamageReason, PrimitiveDamageTracker};
use crate::graphics::{RenderStageStamps, SurfaceFrameOutcome, SurfaceFrameStatus, WindowSurface};
use crate::layout::Size;
use crate::metrics::metrics;
use crate::render::{FrameSnapshot, LayerTreeDiffer, RecordedPrimitives, RenderDeferrals};
use crate::style::Color;
use crate::text::TextMeasurer;
use kui_frame::SlotOutcome;
use wgpu::PresentMode;

/// Owns the GPU surface and damage state for one window, consuming
/// [`FrameSnapshot`]s and presenting them.
///
/// The acquire-ahead pair, `acquire` and `discard_acquired`, belongs to the
/// render loop, its only caller, and is crate-internal. Neither can be
/// called from outside the crate:
///
/// ```compile_fail,E0624
/// fn acquire_ahead(compositor: &mut kui::graphics::Compositor) {
///     compositor.acquire();
/// }
/// ```
///
/// ```compile_fail,E0624
/// fn release(compositor: &mut kui::graphics::Compositor) {
///     compositor.discard_acquired();
/// }
/// ```
///
/// The same shape compiles for a method that is public:
///
/// ```no_run
/// fn modes(compositor: &kui::graphics::Compositor) -> usize {
///     compositor.available_present_modes().len()
/// }
/// ```
pub struct Compositor {
    /// GPU surface for this window (owns swap chain and renderer).
    surface: WindowSurface,
    /// Accumulated repaint damage in logical window coordinates.
    damage: DamageRegion,
    /// Previous submitted primitive list for paint-only damage derivation.
    primitive_damage: PrimitiveDamageTracker,
    /// Phase 3 layer-tree damage differ. Used in place of
    /// `primitive_damage` for frames where at least one `RepaintBoundary`
    /// submitted an [`Arc<Layer>`][crate::render::Layer]; otherwise the
    /// primitive tracker runs against the flat stream as before.
    layer_damage: LayerTreeDiffer,
    /// The stages of the frame in progress: its check's `DamageDiffed`, then
    /// the acquire's `Acquired`.
    stamps: RenderStageStamps,
    /// The render work the last rendered frame deferred. Its fitting
    /// region goes back into `damage` when the frame is submitted; the
    /// render thread takes the counts.
    pending_deferrals: PendingDeferrals,
}

impl Compositor {
    /// Build a compositor from a freshly created [`WindowSurface`].
    ///
    /// Seeds the initial full-damage baseline for `size` and threads the
    /// [`TextMeasurer`] into the primitive damage tracker.
    pub fn new(surface: WindowSurface, size: Size, text_measurer: TextMeasurer) -> Self {
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        Self {
            surface,
            damage,
            primitive_damage: PrimitiveDamageTracker::with_text_measurer(text_measurer),
            layer_damage: LayerTreeDiffer::new(),
            stamps: RenderStageStamps::new(),
            pending_deferrals: PendingDeferrals::default(),
        }
    }

    /// Acquire the drawable for a checked frame whose composite changes the
    /// screen (V1-D12, A9); the render loop then takes again, so a newer
    /// publication replaces the frame. Under Fifo this blocks until the
    /// swapchain frees a drawable. The drawable, or the outcome of a failed
    /// acquire, waits for [`Self::render_checked`].
    ///
    /// Crate-internal: the render loop is the only caller, and it alone
    /// knows when a drawable may be held (never across a wait for a
    /// publication).
    pub(crate) fn acquire(&mut self) {
        self.surface.acquire_frame(&mut self.stamps);
    }

    /// Drop a drawable [`Self::acquire`] took, without presenting it.
    /// Crate-internal, as [`Self::acquire`] is.
    pub(crate) fn discard_acquired(&mut self) {
        self.surface.discard_acquired();
        self.stamps = RenderStageStamps::new();
    }

    /// Diff `snapshot`'s damage against the frames before it, without using
    /// a drawable (A9). `Identical` when the accumulated damage is empty:
    /// nothing on screen would change.
    ///
    /// The render loop calls it before its crate-internal `acquire`, or
    /// after it for a publication that replaces the checked frame, once the
    /// snapshot's riders and forced damage are applied. The region keeps
    /// the damage until a present clears it, so a frame checked and then
    /// replaced leaves its damage to the frame that replaces it, whose check
    /// is therefore `Changed` too.
    pub fn check(&mut self, snapshot: &FrameSnapshot) -> CompositeCheck {
        let recorded = RecordedPrimitives::with_layer_tree(
            &snapshot.primitives,
            &snapshot.primitive_ids,
            &snapshot.boundary_slices,
            snapshot.layer_root.as_ref(),
        );

        damage_after_skipped_primitive(
            &mut self.damage,
            &mut self.primitive_damage,
            self.surface.take_skipped_primitive(),
            snapshot.viewport,
        );
        let check = check_frame_damage(
            &mut self.damage,
            &mut self.layer_damage,
            &mut self.primitive_damage,
            snapshot.viewport,
            recorded,
        );
        self.stamps.mark_damage_diffed();
        record_damage_region_metrics(&self.damage);
        check
    }

    /// A checked frame that is never rendered: a newer publication replaced
    /// it after the acquire (A9), or [`Self::render_checked`] skipped it.
    /// The renderer frees the retained geometry of the boundaries it
    /// re-captured. Its damage stays in the region.
    pub(crate) fn retire_checked(&mut self, snapshot: &FrameSnapshot) {
        self.surface.note_skipped_frame(&snapshot.boundary_slices);
    }

    /// Render and submit a checked `snapshot` into the drawable
    /// [`Self::acquire`] took, or acquire one now.
    ///
    /// A failed acquire skips the frame with its outcome. Empty damage
    /// skips it as [`SlotOutcome::IdenticalComposite`] before the lazy
    /// acquire, and drops a drawable the render loop took ahead (V1-D14,
    /// A9). Either way the frame is retired ([`Self::retire_checked`]), so
    /// the renderer can free the retained geometry of the boundaries it
    /// re-captured now. (What keeps old geometry off the screen is the
    /// capture id on every slice: a skipped frame cannot list a boundary
    /// that re-captured without recording a slice.) Call
    /// [`Self::on_frame_submitted`] with the status to drive the
    /// post-submission damage lifecycle.
    ///
    /// Takes the snapshot mutably (audit C-017): the surface's
    /// sparse-damage-with-slices path splices its damage clears into
    /// `snapshot.primitives` in place. The check consumed the stream
    /// before any mutation; afterwards the snapshot is spent.
    pub(crate) fn render_checked(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        let stamps = std::mem::take(&mut self.stamps);
        if let FrameDisposition::Skip(outcome) =
            frame_disposition(&self.damage, self.surface.take_acquire_failure())
        {
            self.surface.discard_acquired();
            // The renderer never sees this frame, so it cannot retire the
            // retained geometry of a boundary the frame re-captured. Tell
            // it, so that the slots are free before the next frame
            // populates. A later cache hit of the new capture would not
            // replay that geometry either way: the capture ids differ.
            self.retire_checked(snapshot);
            return SurfaceFrameOutcome::skipped_with(outcome, stamps);
        }

        // The frame's render budget r(T) and the instant it runs from: the
        // end of the selection less the check's own time, so the check
        // counts against the budget and the acquire wait does not (PF-15,
        // A9).
        self.surface
            .begin_render_stage(snapshot.render_budget, snapshot.render_started_at);
        #[cfg(feature = "gpu-timing")]
        self.surface.begin_gpu_timing_frame(snapshot.frame_id);
        profiling::scope!("kui::gpu_render_and_present");
        let outcome = self.surface.render_frame_primitives_with_damage_stamped(
            &mut snapshot.primitives,
            snapshot.scale_factor as f32,
            Some(&self.damage),
            &snapshot.boundary_slices,
            stamps,
            Some(snapshot.frame_id),
        );
        // What the renderer deferred in this frame. A frame that is not
        // submitted drops it in `on_frame_submitted`.
        self.pending_deferrals
            .rendered(self.surface.take_render_deferrals());
        // A frame whose lazy acquire failed never reaches the renderer or
        // `finalize_frame`. Drop its GPU-timing tag, so that a later render
        // is not timed under its id, and the retained geometry of the
        // boundaries it re-captured.
        if !outcome.status().is_submitted() {
            #[cfg(feature = "gpu-timing")]
            self.surface.cancel_gpu_timing_frame();
            self.surface.note_skipped_frame(&snapshot.boundary_slices);
        }
        outcome
    }

    /// [`Self::check`], then the crate-internal `render_checked`: one frame
    /// with no acquire ahead of it.
    pub fn composite(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        self.check(snapshot);
        self.render_checked(snapshot)
    }

    /// Drive the post-submission damage lifecycle from a [`composite`] status.
    ///
    /// Once WGPU's present-scheduling call returns, clear accumulated damage
    /// (KUI has submitted the newest content) and
    /// return `true`. Render work the frame deferred and that fits a later
    /// frame leaves its region in the damage. On a [`Skipped`] frame,
    /// retain the damage so the next returned present submission still
    /// paints the right content, and return `false`.
    ///
    /// This is the damage half of the old window-task
    /// `apply_surface_frame_status`; it now lives on the compositor because
    /// the compositor owns the damage state and runs on the render thread.
    /// The re-produce half is the render thread's `WakeReason::RETRY`.
    ///
    /// [`composite`]: Self::composite
    /// [`Skipped`]: SurfaceFrameStatus::Skipped
    pub fn on_frame_submitted(&mut self, status: SurfaceFrameStatus) -> bool {
        self.pending_deferrals.presented(&mut self.damage, status)
    }

    /// The render work the frame just submitted deferred, once. The render
    /// thread signals `WakeReason::DEFERRED` for the fitting work and counts
    /// the rest.
    pub(crate) fn take_render_deferrals(&mut self) -> RenderDeferrals {
        self.pending_deferrals.take()
    }

    /// Resize the GPU surface to a new physical size and force full damage.
    ///
    /// Resizes the swap chain, marks the new viewport fully damaged with
    /// `reason`, and invalidates the primitive tracker so the next diff is a
    /// clean reseed.
    pub fn resize(
        &mut self,
        physical_width: u32,
        physical_height: u32,
        logical_size: Size,
        reason: FullDamageReason,
    ) {
        self.discard_acquired();
        self.surface.resize(physical_width, physical_height);
        self.damage.mark_full_with_reason(logical_size, reason);
        self.primitive_damage.invalidate();
    }

    /// Mark the whole viewport fully damaged and reseed the primitive
    /// tracker, without touching the surface.
    pub fn mark_full_damage(&mut self, size: Size, reason: FullDamageReason) {
        self.damage.mark_full_with_reason(size, reason);
        self.primitive_damage.invalidate();
    }

    /// Clear to `background` from the next frame on. The caller marks full
    /// damage so the whole frame is repainted in it.
    pub fn set_background(&mut self, background: Color) {
        self.surface.set_background(background);
    }

    /// Install the window's Paint-frame request on the renderer.
    pub(crate) fn set_repaint(&mut self, repaint: crate::render::Repaint) {
        self.surface.set_repaint(repaint);
    }

    /// Apply a requested present mode. It is a no-op if the surface's mode
    /// and frame latency already match. A reconfigured surface drops any
    /// held drawable and forces full damage, so the frame carrying the
    /// change is rendered and never skipped as empty (V1-D14).
    pub fn reconfigure_present_mode(&mut self, new_mode: PresentMode, viewport: Size) {
        if self.surface.reconfigure_present_mode(new_mode) {
            self.stamps = RenderStageStamps::new();
            self.mark_full_damage(viewport, FullDamageReason::Surface);
        }
    }

    /// Present modes advertised by the surface at creation time.
    #[inline]
    pub fn available_present_modes(&self) -> &[PresentMode] {
        self.surface.available_present_modes()
    }

    /// Hand each drawable reading that arrived since the last call to
    /// `each`; returns how many the layer's ring dropped unread.
    pub(crate) fn drain_presented(
        &mut self,
        each: impl FnMut(crate::graphics::DrawablePresented),
    ) -> u64 {
        self.surface.drain_presented(each)
    }

    /// The frames whose GPU sentinels finished since the last present
    /// (`metrics`).
    #[cfg(feature = "metrics")]
    pub(crate) fn collect_gpu_completions(&mut self) -> crate::graphics::GpuCompletions {
        self.surface.collect_gpu_completions()
    }

    /// The surface's configured present mode.
    pub(crate) const fn present_mode(&self) -> PresentMode {
        self.surface.present_mode()
    }

    /// The surface's configured frame latency.
    pub(crate) const fn frame_latency(&self) -> u32 {
        self.surface.frame_latency()
    }

    /// Move finished main-pass GPU timings into `out` (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn drain_gpu_frame_timings(
        &mut self,
        out: &mut Vec<kui_frame::timings::GpuFrameTiming>,
    ) {
        self.surface.drain_gpu_frame_timings(out);
    }

    /// Whether main-pass GPU timing is active (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    pub(crate) fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
        self.surface.gpu_timing_status()
    }
}

/// Update `damage` from the freshly recorded primitives.
///
/// Three paths:
/// - Full damage (initial frame, resize): seed both trackers so the
///   next frame's diff is grounded in this frame's content.
/// - Layer-tree path (Phase 3): the layer differ produces rects.
/// - Legacy flat-primitive diff: no boundaries this frame.
pub(crate) fn update_damage_for_frame(
    damage: &mut DamageRegion,
    layer_damage: &mut LayerTreeDiffer,
    primitive_damage: &mut PrimitiveDamageTracker,
    size: Size,
    recorded_primitives: RecordedPrimitives<'_>,
) {
    profiling::scope!("kui::damage_diff");
    if damage.is_full_damage() {
        primitive_damage.replace_recorded(recorded_primitives);
        if let Some(root) = recorded_primitives.layer_tree() {
            layer_damage.reset();
            let _ = layer_damage.diff(root);
        } else {
            layer_damage.reset();
        }
    } else if let Some(root) = recorded_primitives.layer_tree() {
        // Phase 3 path: the layer-tree diff drives damage for
        // boundary-owned content, and the primitive tracker diffs the
        // non-boundary tail (audit D1) — primitives outside every slice
        // are invisible to the layer differ, so without the tail diff a
        // live crosshair over a cached chart base would freeze on
        // screen. The layer rects are handed INTO the tracker so the
        // effect-dependency expansion runs over the frame's merged
        // damage while the previous frame's primitive stream is still
        // retained (audit D6) — the call also updates the tracker's
        // `previous` so a subsequent layer-less frame doesn't diff
        // against stale data.
        profiling::scope!("kui::layer_damage_diff");
        let layer_rects = layer_damage.diff(root);
        let frame_damage = primitive_damage.diff_tail_with_layer_damage_and_replace(
            recorded_primitives,
            &layer_rects,
            size,
        );
        damage.merge(frame_damage);
    } else {
        // No boundaries this frame: legacy flat diff. Reset the layer
        // differ so a future boundary-bearing frame is treated as
        // first-frame-after-fresh-mount and conservatively damages
        // everything.
        layer_damage.reset();
        let primitive_damage_rects =
            primitive_damage.diff_recorded_and_replace(recorded_primitives, size);
        damage.merge(primitive_damage_rects);
    }
    damage.normalize_for_viewport(size);
}

/// Whether a frame's composite changes the screen (A9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositeCheck {
    /// The accumulated damage is empty: the screen already shows this
    /// frame. The render loop acquires nothing for it.
    Identical,
    /// Something on screen changes.
    Changed,
}

/// Diff the frame into `damage` and say whether the screen changes.
fn check_frame_damage(
    damage: &mut DamageRegion,
    layer_damage: &mut LayerTreeDiffer,
    primitive_damage: &mut PrimitiveDamageTracker,
    size: Size,
    recorded_primitives: RecordedPrimitives<'_>,
) -> CompositeCheck {
    update_damage_for_frame(
        damage,
        layer_damage,
        primitive_damage,
        size,
        recorded_primitives,
    );
    if damage.is_empty() {
        CompositeCheck::Identical
    } else {
        CompositeCheck::Changed
    }
}

/// What a composite does with the damage it diffed (V1-D14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameDisposition {
    /// Render and present.
    Render,
    /// Neither render nor present, with this outcome.
    Skip(SlotOutcome),
}

/// A failed acquire decides the frame first: an occluded window reports
/// `Occluded`, and a lost swapchain keeps its one retry. Otherwise empty
/// damage skips. Every rider that must reach the screen (the initial frame,
/// un-occlusion, resize, a present-mode change) marks full damage first, so
/// its frame is never empty.
///
/// V1-D14: no render and no present on empty damage. The old rule (always
/// present, so that Fifo backpressure paced the host loop) is gone: link
/// pacing paces production (ADR-047 rule 1), and an empty-damage frame cost
/// 75-95% of a full frame's CPU (MR-14).
fn frame_disposition(
    damage: &DamageRegion,
    acquire_failure: Option<SlotOutcome>,
) -> FrameDisposition {
    match acquire_failure {
        Some(outcome) => FrameDisposition::Skip(outcome),
        None if damage.is_empty() => FrameDisposition::Skip(SlotOutcome::IdenticalComposite),
        None => FrameDisposition::Render,
    }
}

/// The frame after one that skipped a primitive (its pipeline or glyph was
/// not ready) is drawn in full. The repaint that follows the missing piece
/// carries no damage of its own, and would otherwise be skipped as empty
/// (V1-D14).
fn damage_after_skipped_primitive(
    damage: &mut DamageRegion,
    primitive_damage: &mut PrimitiveDamageTracker,
    skipped: bool,
    viewport: Size,
) {
    if skipped {
        damage.mark_full_with_reason(viewport, FullDamageReason::Surface);
        primitive_damage.invalidate();
    }
}

fn record_damage_region_metrics(damage: &DamageRegion) {
    let bounding_area = damage
        .bounding_rect()
        .map_or(0.0, |rect| rect.width() * rect.height());
    metrics().record_damage_region(
        damage.rects().len() as u64,
        damage.coalesced_rect_count(),
        damage.sparse_area().ceil().max(0.0) as u64,
        bounding_area.ceil().max(0.0) as u64,
    );
}

/// The damage lifecycle after a present call (the body of
/// [`Compositor::on_frame_submitted`]). A submitted frame clears the damage,
/// then marks the region of the render work it deferred that fits a later
/// frame, and returns `true`. A skipped frame retains the damage and
/// returns `false`.
fn damage_after_submit(
    damage: &mut DamageRegion,
    status: SurfaceFrameStatus,
    deferrals: &RenderDeferrals,
) -> bool {
    if !status.is_submitted() {
        return false;
    }
    damage.clear();
    if let Some(region) = deferrals.rearm_region() {
        damage.mark_rect(region);
    }
    true
}

/// The render work the last rendered frame deferred, from the render to
/// the render thread's take after a submitted present.
#[derive(Debug, Default)]
struct PendingDeferrals {
    held: RenderDeferrals,
}

impl PendingDeferrals {
    /// Hold what the renderer deferred in the frame it just rendered, in
    /// place of anything held before.
    const fn rendered(&mut self, deferred: RenderDeferrals) {
        self.held = deferred;
    }

    /// The damage lifecycle after the present call
    /// ([`damage_after_submit`]), with what this frame deferred. A skipped
    /// frame also drops what it deferred: its damage is retained whole,
    /// deferred regions included, so nothing it deferred re-arms a frame.
    fn presented(&mut self, damage: &mut DamageRegion, status: SurfaceFrameStatus) -> bool {
        let submitted = damage_after_submit(damage, status, &self.held);
        if !submitted {
            self.held = RenderDeferrals::default();
        }
        submitted
    }

    /// What the submitted frame deferred, once.
    fn take(&mut self) -> RenderDeferrals {
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::interaction::ElementId;
    use crate::layout::Rect;
    use crate::render::{BoundarySlice, Layer, Primitive, PrimitiveId};
    use crate::style::Color;

    fn assert_send<T: Send>() {}

    #[test]
    fn compositor_is_send() {
        // Phase 2 moves the compositor to a dedicated render thread; it
        // must be `Send` to cross the channel.
        assert_send::<Compositor>();
    }

    #[test]
    fn on_frame_submitted_clears_damage_and_reports_submitted() {
        // The damage half of the old `apply_surface_frame_status`: a
        // submitted frame clears accumulated damage and reports `true`.
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(320.0, 240.0));
        assert!(damage_after_submit(
            &mut damage,
            SurfaceFrameStatus::Submitted,
            &RenderDeferrals::default()
        ));
        assert!(damage.is_empty(), "present must clear damage");
    }

    #[test]
    fn on_frame_submitted_retains_damage_on_skip() {
        // A skipped frame retains damage so the next returned present
        // submission paints the right content, and reports `false`.
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(640.0, 480.0));
        assert!(!damage_after_submit(
            &mut damage,
            SurfaceFrameStatus::Skipped(kui_frame::SlotOutcome::SurfaceLost),
            &RenderDeferrals::default()
        ));
        assert_eq!(
            damage.rect(),
            Some(Rect::from_xywh(0.0, 0.0, 640.0, 480.0)),
            "skip must retain damage for the next successful frame",
        );
    }

    /// A submitted frame that deferred fitting work leaves that work's
    /// region in the damage, so the next frame draws it.
    #[test]
    fn a_submitted_frame_keeps_the_region_of_work_it_deferred() {
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(320.0, 240.0));
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(Rect::from_xywh(10.0, 10.0, 40.0, 20.0), false);
        assert!(damage_after_submit(
            &mut damage,
            SurfaceFrameStatus::Submitted,
            &deferrals
        ));
        assert_eq!(damage.rect(), Some(Rect::from_xywh(10.0, 10.0, 40.0, 20.0)));
    }

    /// Work that never fits leaves nothing in the damage: a re-marked
    /// region would draw it again every frame.
    #[test]
    fn a_submitted_frame_drops_the_region_of_work_that_never_fits() {
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(320.0, 240.0));
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(Rect::from_xywh(10.0, 10.0, 40.0, 20.0), true);
        assert!(damage_after_submit(
            &mut damage,
            SurfaceFrameStatus::Submitted,
            &deferrals
        ));
        assert!(damage.is_empty());
    }

    /// The render work a frame deferred, as the compositor holds it from
    /// the render to the render thread's take.
    fn deferred(region: Rect, never_fits: bool) -> RenderDeferrals {
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(region, never_fits);
        deferrals
    }

    /// A submitted frame leaves the region of the work it deferred in the
    /// damage, and hands what it deferred to the render thread once.
    #[test]
    fn a_submitted_frame_hands_its_deferrals_to_the_render_thread_once() {
        let region = Rect::from_xywh(10.0, 10.0, 40.0, 20.0);
        let mut both = deferred(region, false);
        both.defer(Rect::from_xywh(0.0, 100.0, 8.0, 8.0), true);
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(320.0, 240.0));
        let mut pending = PendingDeferrals::default();
        pending.rendered(both);
        assert!(pending.presented(&mut damage, SurfaceFrameStatus::Submitted));
        assert_eq!(damage.rect(), Some(region));
        let taken = pending.take();
        assert_eq!((taken.fitting(), taken.never_fits()), (1, 1));
        assert_eq!(taken.rearm_region(), Some(region));
        assert!(pending.take().is_empty(), "taken once");
    }

    /// A skipped frame keeps its damage whole and hands nothing over: what
    /// it deferred re-arms no frame, since its retained damage already
    /// covers the next one.
    #[test]
    fn a_skipped_frame_keeps_its_damage_and_hands_over_nothing() {
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(640.0, 480.0));
        let mut pending = PendingDeferrals::default();
        pending.rendered(deferred(Rect::from_xywh(10.0, 10.0, 40.0, 20.0), false));
        assert!(!pending.presented(
            &mut damage,
            SurfaceFrameStatus::Skipped(kui_frame::SlotOutcome::SurfaceLost)
        ));
        assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 640.0, 480.0)));
        assert!(pending.take().is_empty());
    }

    /// Each frame hands over what it deferred itself: a frame after one
    /// whose deferral was skipped, or taken, carries none of it.
    #[test]
    fn each_frame_hands_over_only_what_it_deferred() {
        let first = Rect::from_xywh(10.0, 10.0, 40.0, 20.0);
        let second = Rect::from_xywh(200.0, 100.0, 10.0, 10.0);
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(320.0, 240.0));
        let mut pending = PendingDeferrals::default();
        pending.rendered(deferred(first, false));
        assert!(!pending.presented(
            &mut damage,
            SurfaceFrameStatus::Skipped(kui_frame::SlotOutcome::SurfaceLost)
        ));
        pending.rendered(deferred(second, false));
        assert!(pending.presented(&mut damage, SurfaceFrameStatus::Submitted));
        assert_eq!(damage.rect(), Some(second));
        assert_eq!(pending.take().rearm_region(), Some(second));
        pending.rendered(RenderDeferrals::default());
        assert!(pending.presented(&mut damage, SurfaceFrameStatus::Submitted));
        assert!(damage.is_empty(), "the taken deferral re-marks nothing");
        assert!(pending.take().is_empty());
    }

    #[test]
    fn update_damage_full_seeds_trackers_and_keeps_full_rect() {
        // A full-damage region (initial frame) must stay full after the
        // diff: the trackers are reseeded, not diffed, so the whole
        // viewport remains damaged for this frame.
        let size = Size::new(100.0, 80.0);
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        let primitives = [Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )];
        let ids = [PrimitiveId::root(0)];
        let recorded = RecordedPrimitives::new(&primitives, &ids);

        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            recorded,
        );

        assert!(damage.is_full_damage());
        assert_eq!(
            damage.rect(),
            Some(Rect::from_xywh(0.0, 0.0, 100.0, 80.0)),
            "full damage must cover the whole viewport after reseed",
        );
    }

    fn rect_frame(color: Color) -> ([Primitive; 1], [PrimitiveId; 1]) {
        (
            [Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                color,
            )],
            [PrimitiveId::root(0)],
        )
    }

    #[test]
    fn an_unchanged_frame_checks_identical_and_a_changed_one_changed() {
        let size = Size::new(100.0, 80.0);
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();
        let mut check = |damage: &mut DamageRegion, color: Color| {
            let (primitives, ids) = rect_frame(color);
            check_frame_damage(
                damage,
                &mut layer_damage,
                &mut primitive_damage,
                size,
                RecordedPrimitives::new(&primitives, &ids),
            )
        };
        assert_eq!(
            check(&mut damage, Color::RED),
            CompositeCheck::Changed,
            "the first frame"
        );
        damage.clear(); // presented
        assert_eq!(check(&mut damage, Color::RED), CompositeCheck::Identical);
        assert_eq!(check(&mut damage, Color::BLUE), CompositeCheck::Changed);
    }

    #[test]
    fn a_replaced_frames_damage_stays_for_the_frame_that_replaces_it() {
        // A9: frame 2 is checked and then replaced by frame 3, which looks
        // like frame 2. Frame 3's own diff is empty, but frame 2's damage
        // was never presented, so frame 3 must still render it.
        let size = Size::new(100.0, 80.0);
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();
        let mut check = |damage: &mut DamageRegion, color: Color| {
            let (primitives, ids) = rect_frame(color);
            check_frame_damage(
                damage,
                &mut layer_damage,
                &mut primitive_damage,
                size,
                RecordedPrimitives::new(&primitives, &ids),
            )
        };
        check(&mut damage, Color::RED);
        damage.clear(); // frame 1 presented
        assert_eq!(
            check(&mut damage, Color::BLUE),
            CompositeCheck::Changed,
            "frame 2"
        );
        // Frame 2 is replaced: nothing presents, nothing clears.
        assert_eq!(
            check(&mut damage, Color::BLUE),
            CompositeCheck::Changed,
            "frame 3 keeps frame 2's damage"
        );
        assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)));
    }

    /// A frame whose renderer deferred fitting work leaves its region in
    /// the damage, so the re-armed frame, though its recording is
    /// unchanged, checks `Changed` and renders: the check before the
    /// acquire never skips deferred work. Once nothing is deferred, the
    /// next unchanged frame checks `Identical` and acquires nothing.
    #[test]
    fn an_unchanged_frame_after_a_fitting_deferral_checks_changed() {
        let size = Size::new(100.0, 80.0);
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();
        let mut check = |damage: &mut DamageRegion| {
            let (primitives, ids) = rect_frame(Color::RED);
            check_frame_damage(
                damage,
                &mut layer_damage,
                &mut primitive_damage,
                size,
                RecordedPrimitives::new(&primitives, &ids),
            )
        };
        let region = Rect::from_xywh(40.0, 20.0, 30.0, 30.0);
        let mut pending = PendingDeferrals::default();
        assert_eq!(check(&mut damage), CompositeCheck::Changed, "frame 1");
        pending.rendered(deferred(region, false));
        assert!(pending.presented(&mut damage, SurfaceFrameStatus::Submitted));
        assert_eq!(pending.take().fitting(), 1);

        assert_eq!(
            check(&mut damage),
            CompositeCheck::Changed,
            "the re-armed frame"
        );
        assert_eq!(frame_disposition(&damage, None), FrameDisposition::Render);
        assert_eq!(damage.rect(), Some(region));
        pending.rendered(RenderDeferrals::default());
        assert!(pending.presented(&mut damage, SurfaceFrameStatus::Submitted));

        assert_eq!(check(&mut damage), CompositeCheck::Identical, "then idle");
    }

    /// Work that never fits leaves no region, so the next unchanged frame
    /// is an identical composite: it acquires nothing and draws nothing.
    #[test]
    fn an_unchanged_frame_after_work_that_never_fits_checks_identical() {
        let size = Size::new(100.0, 80.0);
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();
        let mut check = |damage: &mut DamageRegion| {
            let (primitives, ids) = rect_frame(Color::RED);
            check_frame_damage(
                damage,
                &mut layer_damage,
                &mut primitive_damage,
                size,
                RecordedPrimitives::new(&primitives, &ids),
            )
        };
        let mut pending = PendingDeferrals::default();
        assert_eq!(check(&mut damage), CompositeCheck::Changed, "frame 1");
        pending.rendered(deferred(Rect::from_xywh(40.0, 20.0, 30.0, 30.0), true));
        assert!(pending.presented(&mut damage, SurfaceFrameStatus::Submitted));
        assert_eq!(pending.take().never_fits(), 1);
        assert_eq!(check(&mut damage), CompositeCheck::Identical);
        assert_eq!(
            frame_disposition(&damage, None),
            FrameDisposition::Skip(SlotOutcome::IdenticalComposite)
        );
    }

    /// Build one frame's recorded stream for the D1 scenario: a single
    /// boundary slice owning `primitives[0]` plus a tail primitive at
    /// index 1, and a layer tree whose only leaf is the boundary's
    /// picture. The leaf `Arc` is supplied by the caller so frame 2 can
    /// resubmit the exact same `Arc` (cache hit), while the container
    /// root is rebuilt per frame exactly like
    /// `RenderContext::build_layer_tree` does.
    fn boundary_plus_tail_frame(
        boundary_id: ElementId,
        leaf: &Arc<Layer>,
        boundary_primitive: Primitive,
        tail_primitive: Primitive,
        cache_hit: bool,
    ) -> (
        Vec<Primitive>,
        Vec<PrimitiveId>,
        Vec<BoundarySlice>,
        Arc<Layer>,
    ) {
        let primitives = vec![boundary_primitive, tail_primitive];
        let ids = vec![PrimitiveId::element(boundary_id, 0), PrimitiveId::root(0)];
        let slices = vec![BoundarySlice {
            boundary_id,
            capture_id: crate::render::BoundaryCaptureId::next(),
            start: 0,
            end: 1,
            cache_hit,
            replay_delta: None,
        }];
        let root = Layer::container(ElementId::from_raw(9999), vec![Arc::clone(leaf)]);
        (primitives, ids, slices, root)
    }

    #[test]
    fn boundary_plus_changed_tail_damages_the_tail() {
        // Audit D1: with a boundary on screen the damage path is the
        // layer-tree diff — but primitives OUTSIDE every boundary (the
        // "tail": live crosshair over a cached chart base) must still be
        // diffed. A tail-only change must produce damage covering the
        // tail primitive's bounds even when the boundary layer is a
        // cache-hit (`Arc::ptr_eq`) resubmission.
        let size = Size::new(200.0, 200.0);
        let boundary_id = ElementId::from_raw(7);
        let boundary_rect = Rect::from_xywh(100.0, 100.0, 20.0, 20.0);
        let tail_rect = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);

        let boundary_primitive = Primitive::filled_rect(boundary_rect, Color::RED);
        let leaf_primitives: Arc<[Primitive]> = Arc::from(vec![boundary_primitive.clone()]);
        let leaf_ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::element(boundary_id, 0)]);
        let leaf = Layer::picture(boundary_id, boundary_rect, leaf_primitives, leaf_ids);

        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        // Frame 1: boundary + tail rect in color A. Full damage seeds
        // both trackers.
        let (primitives1, ids1, slices1, root1) = boundary_plus_tail_frame(
            boundary_id,
            &leaf,
            boundary_primitive.clone(),
            Primitive::filled_rect(tail_rect, Color::RED),
            false,
        );
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_layer_tree(&primitives1, &ids1, &slices1, Some(&root1)),
        );
        damage.clear();

        // Frame 2: identical boundary Arc (cache hit), tail rect changes
        // color A -> B at the same geometry.
        let (primitives2, ids2, slices2, root2) = boundary_plus_tail_frame(
            boundary_id,
            &leaf,
            boundary_primitive,
            Primitive::filled_rect(tail_rect, Color::BLUE),
            true,
        );
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_layer_tree(&primitives2, &ids2, &slices2, Some(&root2)),
        );

        assert!(
            !damage.is_empty(),
            "a changed tail primitive must produce damage on the layer-tree path",
        );
        let bounds = damage.rect().expect("damage present");
        assert!(
            bounds.intersects(&tail_rect),
            "damage must intersect the changed tail rect {tail_rect:?}, got {bounds:?}",
        );
    }

    #[test]
    fn boundary_plus_stable_tail_emits_zero_damage() {
        // Companion invariant to `boundary_plus_changed_tail_damages_the_tail`:
        // a stable boundary (same Arc) plus a byte-identical tail must
        // still produce ZERO damage — the tail diff must not regress the
        // cache-hit fast path.
        let size = Size::new(200.0, 200.0);
        let boundary_id = ElementId::from_raw(7);
        let boundary_rect = Rect::from_xywh(100.0, 100.0, 20.0, 20.0);
        let tail_rect = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);

        let boundary_primitive = Primitive::filled_rect(boundary_rect, Color::RED);
        let leaf_primitives: Arc<[Primitive]> = Arc::from(vec![boundary_primitive.clone()]);
        let leaf_ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::element(boundary_id, 0)]);
        let leaf = Layer::picture(boundary_id, boundary_rect, leaf_primitives, leaf_ids);

        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        for (frame, cache_hit) in [(1, false), (2, true)] {
            let (primitives, ids, slices, root) = boundary_plus_tail_frame(
                boundary_id,
                &leaf,
                boundary_primitive.clone(),
                Primitive::filled_rect(tail_rect, Color::RED),
                cache_hit,
            );
            update_damage_for_frame(
                &mut damage,
                &mut layer_damage,
                &mut primitive_damage,
                size,
                RecordedPrimitives::with_layer_tree(&primitives, &ids, &slices, Some(&root)),
            );
            if frame == 1 {
                damage.clear();
            }
        }

        assert!(
            damage.is_empty(),
            "stable boundary + stable tail must stay zero-damage; got {:?}",
            damage.rects(),
        );
    }

    /// Build the production damage-pipeline input for a frame that mixes
    /// the imperative `RenderContext::with_repaint_boundary` API (a slice
    /// with no submitted layer) and an element `RepaintBoundary` (a slice
    /// whose id is present in the submitted layer tree).
    fn imperative_plus_element_boundary_frame(
        imperative_id: ElementId,
        element_id: ElementId,
        element_leaf: &Arc<Layer>,
        imperative_primitive: Primitive,
        element_primitive: Primitive,
        imperative_cache_hit: bool,
        element_cache_hit: bool,
    ) -> (
        Vec<Primitive>,
        Vec<PrimitiveId>,
        Vec<BoundarySlice>,
        Arc<Layer>,
    ) {
        let primitives = vec![imperative_primitive, element_primitive];
        let ids = vec![
            PrimitiveId::element(imperative_id, 0),
            PrimitiveId::element(element_id, 0),
        ];
        let slices = vec![
            BoundarySlice {
                boundary_id: imperative_id,
                capture_id: crate::render::BoundaryCaptureId::next(),
                start: 0,
                end: 1,
                cache_hit: imperative_cache_hit,
                replay_delta: None,
            },
            BoundarySlice {
                boundary_id: element_id,
                capture_id: crate::render::BoundaryCaptureId::next(),
                start: 1,
                end: 2,
                cache_hit: element_cache_hit,
                replay_delta: None,
            },
        ];
        let root = Layer::container(ElementId::from_raw(9999), vec![Arc::clone(element_leaf)]);
        (primitives, ids, slices, root)
    }

    #[test]
    fn mixed_layer_frame_diffs_changed_imperative_boundary_slice() {
        // Audit F16 production path: submitting any element boundary layer
        // selects the layer-tree damage path for the whole frame. An
        // imperative boundary slice has no corresponding layer, so its
        // changed bytes must still be diffed by PrimitiveDamageTracker.
        let size = Size::new(240.0, 160.0);
        let imperative_id = ElementId::from_raw(41);
        let element_id = ElementId::from_raw(42);
        let imperative_rect = Rect::from_xywh(10.0, 10.0, 40.0, 30.0);
        let element_rect = Rect::from_xywh(160.0, 20.0, 30.0, 30.0);

        let element_primitive = Primitive::filled_rect(element_rect, Color::GREEN);
        let element_leaf = Layer::picture(
            element_id,
            element_rect,
            Arc::from(vec![element_primitive.clone()]),
            Arc::from(vec![PrimitiveId::element(element_id, 0)]),
        );

        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        let (primitives1, ids1, slices1, root1) = imperative_plus_element_boundary_frame(
            imperative_id,
            element_id,
            &element_leaf,
            Primitive::filled_rect(imperative_rect, Color::RED),
            element_primitive.clone(),
            false,
            false,
        );
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_layer_tree(&primitives1, &ids1, &slices1, Some(&root1)),
        );
        damage.clear();

        let (primitives2, ids2, slices2, root2) = imperative_plus_element_boundary_frame(
            imperative_id,
            element_id,
            &element_leaf,
            Primitive::filled_rect(imperative_rect, Color::BLUE),
            element_primitive,
            false,
            true,
        );
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_layer_tree(&primitives2, &ids2, &slices2, Some(&root2)),
        );

        assert!(
            damage
                .rects()
                .iter()
                .any(|rect| rect.intersects(&imperative_rect)),
            "the layer-tree path must retain primitive diff ownership for the changed \
             imperative boundary {imperative_rect:?}; got {:?}",
            damage.rects(),
        );
    }

    #[test]
    fn layerless_cache_hit_is_verified_against_last_consumed_frame() {
        // Audit F17 production path: frame B is produced and dropped by the
        // mailbox after re-capturing BLUE. Frame C legitimately reports a
        // cache hit relative to B, but the compositor last consumed frame A
        // (RED). Trusting only C's annotation would skip real A -> C damage.
        let size = Size::new(120.0, 80.0);
        let boundary_id = ElementId::from_raw(51);
        let rect = Rect::from_xywh(15.0, 12.0, 45.0, 30.0);
        let ids = [PrimitiveId::element(boundary_id, 0)];

        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        // Consumed frame A.
        let frame_a = [Primitive::filled_rect(rect, Color::RED)];
        let miss = [BoundarySlice {
            boundary_id,
            capture_id: crate::render::BoundaryCaptureId::next(),
            start: 0,
            end: 1,
            cache_hit: false,
            replay_delta: None,
        }];
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_boundaries(&frame_a, &ids, &miss),
        );
        damage.clear();

        // Produced frame B (BLUE, cache miss) is intentionally absent here:
        // FrameMailbox dropped it before the compositor consumed it.

        // Consumed frame C replays B's BLUE capture as a producer-side hit.
        let frame_c = [Primitive::filled_rect(rect, Color::BLUE)];
        let producer_hit = [BoundarySlice {
            boundary_id,
            capture_id: crate::render::BoundaryCaptureId::next(),
            start: 0,
            end: 1,
            cache_hit: true,
            replay_delta: None,
        }];
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_boundaries(&frame_c, &ids, &producer_hit),
        );

        assert!(
            damage.rects().iter().any(|damage| damage.intersects(&rect)),
            "a producer-side cache hit must be demoted when its bytes differ from the \
             last compositor-consumed frame; got {:?}",
            damage.rects(),
        );
    }

    /// Audit D6: `expand_effect_dependencies` (a BackdropBlur must
    /// re-render its FULL sample bounds whenever damage intersects them
    /// — the GPU source copy reads the retained framebuffer, so partial
    /// redraws mix stale blur output into the copy) ran on the
    /// flat/segmented path but NOT on the layer path: D1's tail diff
    /// mirrors range bookkeeping only. A tail rect changing inside a
    /// blur's sample bounds on a boundary-bearing frame damaged only
    /// the rect — stale blur fringe.
    #[test]
    fn boundary_bearing_frame_expands_tail_damage_to_blur_sample_bounds() {
        use crate::layout::CornerRadii;
        use crate::render::BackdropBlurPrimitive;

        let size = Size::new(200.0, 160.0);
        let boundary_id = ElementId::from_raw(7);
        let boundary_rect = Rect::from_xywh(150.0, 10.0, 20.0, 20.0);

        let boundary_primitive = Primitive::filled_rect(boundary_rect, Color::RED);
        let leaf_primitives: Arc<[Primitive]> = Arc::from(vec![boundary_primitive.clone()]);
        let leaf_ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::element(boundary_id, 0)]);
        let leaf = Layer::picture(boundary_id, boundary_rect, leaf_primitives, leaf_ids);

        // Tail: a small rect INSIDE the blur's sample region, then the
        // blur itself. sample_bounds = blur bounds (20,20 → 50,50)
        // outset by radius 12 → (8, 8, 54, 54); the boundary sits
        // outside it so the cache-hit layer contributes nothing.
        let blur = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(20.0, 20.0, 30.0, 30.0),
            CornerRadii::ZERO,
            12.0,
        ));
        let sample_bounds = Rect::from_xywh(8.0, 8.0, 54.0, 54.0);
        let tail_rect = Rect::from_xywh(12.0, 12.0, 8.0, 8.0);

        let frame = |tail_color: Color,
                     cache_hit: bool|
         -> (
            Vec<Primitive>,
            Vec<PrimitiveId>,
            Vec<BoundarySlice>,
            Arc<Layer>,
        ) {
            let primitives = vec![
                boundary_primitive.clone(),
                Primitive::filled_rect(tail_rect, tail_color),
                blur.clone(),
            ];
            let ids = vec![
                PrimitiveId::element(boundary_id, 0),
                PrimitiveId::root(0),
                PrimitiveId::root(1),
            ];
            let slices = vec![BoundarySlice {
                boundary_id,
                capture_id: crate::render::BoundaryCaptureId::next(),
                start: 0,
                end: 1,
                cache_hit,
                replay_delta: None,
            }];
            let root = Layer::container(ElementId::from_raw(9999), vec![Arc::clone(&leaf)]);
            (primitives, ids, slices, root)
        };

        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        // Frame 1 seeds; frame 2 changes the tail rect's color inside
        // the blur's sample bounds while the boundary stays a cache hit.
        let (primitives1, ids1, slices1, root1) = frame(Color::RED, false);
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_layer_tree(&primitives1, &ids1, &slices1, Some(&root1)),
        );
        damage.clear();

        let (primitives2, ids2, slices2, root2) = frame(Color::GREEN, true);
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::with_layer_tree(&primitives2, &ids2, &slices2, Some(&root2)),
        );

        assert!(
            !damage.is_empty(),
            "a changed tail primitive must produce damage",
        );
        assert!(
            damage
                .rects()
                .iter()
                .any(|rect| rect.contains_rect(&sample_bounds)),
            "damage must cover the blur's FULL sample bounds {sample_bounds:?} \
             (retained-framebuffer source copy), not just the changed rect; \
             got {:?}",
            damage.rects(),
        );
    }

    /// D6 companion: the flat path and the layer path must produce the
    /// SAME expanded damage coverage for the same scene — the layer
    /// path's expansion reuses `expand_effect_dependencies` with the
    /// same prev/current primitive streams the flat path threads.
    #[test]
    fn flat_and_layer_paths_expand_effects_equivalently() {
        use crate::layout::CornerRadii;
        use crate::render::BackdropBlurPrimitive;

        let size = Size::new(200.0, 160.0);
        let boundary_id = ElementId::from_raw(7);
        let boundary_rect = Rect::from_xywh(150.0, 10.0, 20.0, 20.0);

        let boundary_primitive = Primitive::filled_rect(boundary_rect, Color::RED);
        let leaf_primitives: Arc<[Primitive]> = Arc::from(vec![boundary_primitive.clone()]);
        let leaf_ids: Arc<[PrimitiveId]> = Arc::from(vec![PrimitiveId::element(boundary_id, 0)]);
        let leaf = Layer::picture(boundary_id, boundary_rect, leaf_primitives, leaf_ids);

        let blur = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(20.0, 20.0, 30.0, 30.0),
            CornerRadii::ZERO,
            12.0,
        ));
        let tail_rect = Rect::from_xywh(12.0, 12.0, 8.0, 8.0);

        let primitives_for = |tail_color: Color| -> Vec<Primitive> {
            vec![
                boundary_primitive.clone(),
                Primitive::filled_rect(tail_rect, tail_color),
                blur.clone(),
            ]
        };
        let ids = vec![
            PrimitiveId::element(boundary_id, 0),
            PrimitiveId::root(0),
            PrimitiveId::root(1),
        ];

        // Drive the SAME two-frame scene through both paths: identical
        // primitive streams and ids; the layer run adds the boundary
        // slice + cache-hit Arc, the flat run records no slices.
        let run = |with_layers: bool| -> Vec<Rect> {
            let mut damage = DamageRegion::new();
            damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
            let mut layer_damage = LayerTreeDiffer::new();
            let mut primitive_damage = PrimitiveDamageTracker::new();

            for (frame, color) in [(1, Color::RED), (2, Color::GREEN)] {
                let primitives = primitives_for(color);
                let slices = if with_layers {
                    vec![BoundarySlice {
                        boundary_id,
                        capture_id: crate::render::BoundaryCaptureId::next(),
                        start: 0,
                        end: 1,
                        cache_hit: frame == 2,
                        replay_delta: None,
                    }]
                } else {
                    Vec::new()
                };
                let root = with_layers
                    .then(|| Layer::container(ElementId::from_raw(9999), vec![Arc::clone(&leaf)]));
                update_damage_for_frame(
                    &mut damage,
                    &mut layer_damage,
                    &mut primitive_damage,
                    size,
                    RecordedPrimitives::with_layer_tree(&primitives, &ids, &slices, root.as_ref()),
                );
                if frame == 1 {
                    damage.clear();
                }
            }

            let mut rects = damage.rects().to_vec();
            rects.sort_by(|a, b| {
                (a.origin.x, a.origin.y, a.size.width, a.size.height)
                    .partial_cmp(&(b.origin.x, b.origin.y, b.size.width, b.size.height))
                    .expect("finite damage rects")
            });
            rects
        };

        let flat = run(false);
        let layered = run(true);
        assert_eq!(
            flat, layered,
            "flat and layer damage paths must produce identical expanded \
             coverage for the same scene",
        );
    }

    #[test]
    fn update_damage_steady_state_diffs_moved_primitive() {
        // Frame 1: full damage reseeds the tracker. Frame 2 (not full):
        // a moved primitive must produce sparse damage covering both the
        // old and new positions, proving the diff runs against the
        // snapshot-derived stream rather than re-marking everything.
        let size = Size::new(200.0, 200.0);
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(size, FullDamageReason::InitialFrame);
        let mut layer_damage = LayerTreeDiffer::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();

        let frame1 = [Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )];
        let ids = [PrimitiveId::root(0)];
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::new(&frame1, &ids),
        );
        damage.clear();

        let frame2 = [Primitive::filled_rect(
            Rect::from_xywh(50.0, 50.0, 10.0, 10.0),
            Color::RED,
        )];
        update_damage_for_frame(
            &mut damage,
            &mut layer_damage,
            &mut primitive_damage,
            size,
            RecordedPrimitives::new(&frame2, &ids),
        );

        assert!(!damage.is_full_damage());
        assert!(
            !damage.is_empty(),
            "a moved primitive must produce sparse damage",
        );
        let bounds = damage.rect().expect("damage present");
        // A move damages both the vacated and the new position.
        assert!(
            bounds.contains_rect(&Rect::from_xywh(0.0, 0.0, 10.0, 10.0)),
            "damage must cover the primitive's old position, got {bounds:?}",
        );
        assert!(
            bounds.contains_rect(&Rect::from_xywh(50.0, 50.0, 10.0, 10.0)),
            "damage must cover the primitive's new position, got {bounds:?}",
        );
    }

    #[test]
    fn a_failed_acquire_decides_first_and_empty_damage_is_an_identical_composite() {
        let mut damage = DamageRegion::new();
        assert_eq!(
            frame_disposition(&damage, None),
            FrameDisposition::Skip(SlotOutcome::IdenticalComposite)
        );
        for failure in [
            SlotOutcome::Occluded,
            SlotOutcome::SurfaceLost,
            SlotOutcome::SurfaceOutdated,
            SlotOutcome::AcquireTimeout,
        ] {
            assert_eq!(
                frame_disposition(&damage, Some(failure)),
                FrameDisposition::Skip(failure)
            );
        }
        damage.mark_full(Size::new(10.0, 10.0));
        assert_eq!(frame_disposition(&damage, None), FrameDisposition::Render);
        assert_eq!(
            frame_disposition(&damage, Some(SlotOutcome::AcquireTimeout)),
            FrameDisposition::Skip(SlotOutcome::AcquireTimeout)
        );
    }

    #[test]
    fn riders_force_damage_so_their_frames_render() {
        // The initial frame and un-occlusion mark InitialFrame, resize marks
        // Resize, and a present-mode reconfigure marks Surface.
        for reason in [
            FullDamageReason::InitialFrame,
            FullDamageReason::Resize,
            FullDamageReason::Surface,
        ] {
            let mut damage = DamageRegion::new();
            damage.mark_full_with_reason(Size::new(320.0, 240.0), reason);
            assert_eq!(
                frame_disposition(&damage, None),
                FrameDisposition::Render,
                "{reason:?}"
            );
        }
    }

    /// After a frame that skipped a primitive, a frame with no other damage
    /// renders in full instead of being skipped as empty.
    #[test]
    fn a_skipped_primitive_makes_the_next_frame_render_in_full() {
        let size = Size::new(200.0, 100.0);
        let mut damage = DamageRegion::new();
        let mut primitive_damage = PrimitiveDamageTracker::new();
        damage_after_skipped_primitive(&mut damage, &mut primitive_damage, false, size);
        assert!(matches!(
            frame_disposition(&damage, None),
            FrameDisposition::Skip(SlotOutcome::IdenticalComposite)
        ));
        damage_after_skipped_primitive(&mut damage, &mut primitive_damage, true, size);
        assert!(damage.is_full_damage());
        assert!(matches!(
            frame_disposition(&damage, None),
            FrameDisposition::Render
        ));
    }
}
