//! The work the unified renderer does in a frame, counted where it is done.
//!
//! The counting sites add to the renderer's `frame_work`, which
//! `render_source_v2` starts at zero right after the frame arena turns over
//! and records exactly once on each of its return paths: into the
//! process-wide metrics collector, and, under `test-introspection`, into the
//! renderer's own running total. A GPU test reads that total
//! (`UnifiedRenderer::render_work`), so tests drawing in parallel do not
//! read each other's work from the collector they share.
//!
//! The uniform ring and the frame arena write uniforms and make bind groups
//! in their own methods, so each keeps its own counts, and the record takes
//! them into the frame's.

use crate::metrics::metrics;

use super::UnifiedRenderer;

/// The work the unified renderer did in one frame, counted where the work
/// happens and recorded once per frame into [`crate::metrics::FrameMetrics`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderWorkCounts {
    /// Primitives handed to the CPU tessellator, whether or not they
    /// emitted geometry: geometry leaves and the static-graphic,
    /// backdrop-blur and shader singletons. A group's children count when
    /// they reach it and the group itself does not; a cache-hit boundary
    /// slice's replay counts nothing.
    pub tessellated_primitives: u64,
    /// Top-level primitives occlusion dropped. Always 0 on a frame with
    /// boundary slices, where occlusion does not run.
    pub occlusion_culled: u64,
    /// Effect source fills: a framebuffer copy for a backdrop blur, or an
    /// offscreen render of a blur job's or shader effect's subtree. Blur
    /// jobs come from blur groups and from vector-supersample and
    /// compositing groups (radius 0, same path). A backdrop blur copies
    /// and blurs again for each composite it draws, so once per damage
    /// scissor that meets its batch scissor (see `effect_composites`).
    pub effect_copies: u64,
    /// Separable blur passes (two per blur-job or backdrop evaluation).
    pub effect_blur_passes: u64,
    /// Effect composite draws (blur-job, shader-effect and backdrop
    /// composites): one per damage scissor that intersects the
    /// composite's batch scissor. An unclipped composite's batch scissor
    /// is the whole viewport, so it draws once per damage scissor even
    /// where its quad has no pixel.
    pub effect_composites: u64,
    /// Uniform buffer writes: one per run of uniform-ring slots the frame
    /// flushes, one per uniform the frame arena writes outside the ring
    /// (repaint-boundary origin overrides, raster composites and raster
    /// capture passes), and one for the viewport and one for the line-AA
    /// uniform when the frame changed it.
    pub uniform_writes: u64,
    /// Bind groups the renderer made: the uniform ring's (one per arena
    /// block and layout, by the first slot that lands there), one per
    /// uniform the frame arena binds outside the ring, and the texture
    /// groups of a scratch texture's first blur sample, a static graphic's
    /// resolve and a raster snapshot. The glyph atlas's group, which the
    /// atlas makes again when it grows, is left out.
    pub bind_groups_created: u64,
}

impl RenderWorkCounts {
    /// Adds `frame`'s counts to these, field by field.
    #[cfg(any(test, feature = "test-introspection"))]
    fn accumulate(&mut self, frame: Self) {
        self.tessellated_primitives += frame.tessellated_primitives;
        self.occlusion_culled += frame.occlusion_culled;
        self.effect_copies += frame.effect_copies;
        self.effect_blur_passes += frame.effect_blur_passes;
        self.effect_composites += frame.effect_composites;
        self.uniform_writes += frame.uniform_writes;
        self.bind_groups_created += frame.bind_groups_created;
    }
}

impl UnifiedRenderer {
    /// Starts the counts held in `frame_work` at zero. Called right after
    /// the frame arena's `begin_frame`, so what those counts record outside
    /// a frame (a test that tessellates directly) never lands in a frame's
    /// counts. The uniform ring and the frame arena keep their own uniform
    /// write and bind-group counts, which only [`Self::flush_frame_work`]
    /// takes: a uniform either of them stages, writes or binds outside a
    /// frame is counted in the next frame.
    pub(super) fn reset_frame_work(&mut self) {
        self.frame_work = RenderWorkCounts::default();
    }

    /// Records the frame's counts. Called exactly once on every return path
    /// of `render_source_v2`, after the uniform ring's flush or discard, so
    /// the frame's writes of its staged uniforms are among them.
    pub(super) fn flush_frame_work(&mut self) {
        let (ring_writes, ring_groups) = self.uniform_ring.take_frame_counts();
        let (arena_writes, arena_groups) = self.frame_arena_pool.take_frame_counts();
        self.frame_work.uniform_writes += ring_writes + arena_writes;
        self.frame_work.bind_groups_created += ring_groups + arena_groups;
        let frame = self.frame_work;
        metrics().record_render_prep(frame.tessellated_primitives, frame.occlusion_culled);
        metrics().record_effect_work(
            frame.effect_copies,
            frame.effect_blur_passes,
            frame.effect_composites,
        );
        metrics().record_render_bindings(frame.uniform_writes, frame.bind_groups_created);
        #[cfg(any(test, feature = "test-introspection"))]
        self.work_total.accumulate(frame);
    }

    /// The work this renderer has done since it was made, summed over its
    /// frames. A test reads it before and after one frame.
    #[cfg(any(test, feature = "test-introspection"))]
    pub const fn render_work(&self) -> RenderWorkCounts {
        self.work_total
    }
}
