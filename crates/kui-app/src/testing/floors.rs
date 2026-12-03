//! The floors: one-line asserts on a [`Harness`], each with a stated
//! warm-up. Each has a planted-failure control in `tests/floors.rs`.

use kui_core::phase::MEASURE;
use kui_counters::alloc::Snapshot;
use kui_render::regions::AllocRegion;

use super::Harness;

/// Ticks [`Harness::assert_no_allocs`] runs before it counts: a tick's
/// first frames grow the frame's buffers (the drain list, the delta's,
/// the renderer's slabs and staging).
pub const ALLOC_WARM_UP: u32 = 16;

impl Harness {
    /// Nothing asked for, nothing done: `refreshes` refreshes build
    /// nothing and present nothing, the link stays stopped and nothing is
    /// armed.
    ///
    /// Warm-up: it first steps until the window is idle (its last frame
    /// built, the link stopped after two idle slots, nothing armed; at
    /// most 16 refreshes) and holds nothing of those.
    ///
    /// # Panics
    ///
    /// On the first refresh that builds, presents, runs the link or arms
    /// a deadline. The message names the nodes whose Paint wake asks for
    /// every frame ([`kui_core::phase::Phases::every_frame_wakers`]).
    pub fn assert_idle(&mut self, refreshes: u32) {
        assert!(
            self.settled(),
            "idle floor: the window still builds, runs its link or arms a deadline after 16 \
             refreshes (every-frame Paint wakers: {:?}): {self:?}",
            self.core().phases().every_frame_wakers(self.period())
        );
        for refresh in 0..refreshes {
            let step = self.step();
            assert!(
                step.builds == 0 && step.frames == 0,
                "idle floor: refresh {refresh} of {refreshes} built or presented (every-frame \
                 Paint wakers: {:?}): {step:?}",
                self.core().phases().every_frame_wakers(self.period())
            );
            assert!(
                !self.link_running() && self.armed().is_none(),
                "idle floor: refresh {refresh} of {refreshes} runs the link or arms {:?}",
                self.armed()
            );
        }
    }

    /// Asked, but nothing new: each of `refreshes` refreshes runs `tick`
    /// first and builds, and every build is clean, so nothing is acquired
    /// or presented.
    ///
    /// Warm-up: none. A tick's first frame is held too.
    ///
    /// # Panics
    ///
    /// On the first refresh that builds nothing, or presents.
    pub fn assert_clean(&mut self, refreshes: u32, mut tick: impl FnMut(&mut Self)) {
        for refresh in 0..refreshes {
            tick(self);
            let step = self.step();
            assert!(
                step.builds >= 1 && step.clean == step.builds && step.frames == 0,
                "clean floor: refresh {refresh} of {refreshes} (a tick each): {step:?}"
            );
        }
    }

    /// A steady frame allocates nothing: `frames` refreshes, each running
    /// `tick` first and building at least one frame, allocate nothing on
    /// the app side or in the renderer's own work. Returns the counts,
    /// whose wgpu region it does not hold.
    ///
    /// The tick runs inside the counted region. Install
    /// `kui_counters::alloc::Counting` as the test binary's global
    /// allocator, tagged with `kui_render::regions::current_index` when
    /// the window draws (untagged, wgpu's allocations would count as the
    /// app's). A planted allocation is counted first, so a zero is a
    /// reading.
    ///
    /// Warm-up: [`ALLOC_WARM_UP`] ticks, not counted.
    ///
    /// # Panics
    ///
    /// When the planted allocation is not counted, a refresh builds
    /// nothing, or the counted refreshes allocated.
    pub fn assert_no_allocs(&mut self, frames: u32, mut tick: impl FnMut(&mut Self)) -> Snapshot {
        let before = Snapshot::now();
        drop(std::hint::black_box(Box::new(0_u64)));
        assert_eq!(
            Snapshot::now().since(before).allocs(),
            1,
            "allocation floor: a planted allocation was not counted; install \
             `kui_counters::alloc::Counting` as the test binary's global allocator"
        );
        for _ in 0..ALLOC_WARM_UP {
            tick(self);
            self.step();
        }
        let before = Snapshot::now();
        let mut idle = 0;
        for _ in 0..frames {
            tick(self);
            if self.step().builds == 0 {
                idle += 1;
            }
        }
        let counts = Snapshot::now().since(before);
        assert_eq!(
            idle, 0,
            "allocation floor: {idle} of {frames} ticks built no frame"
        );
        let region = |region: AllocRegion| counts.region(region as usize).allocs;
        let (app, own, wgpu) = (
            region(AllocRegion::None),
            region(AllocRegion::Own),
            region(AllocRegion::Wgpu),
        );
        assert!(
            app == 0 && own == 0,
            "allocation floor: {frames} frames allocated {app} times on the app side and {own} \
             in the renderer's own work ({wgpu} inside wgpu, not held)"
        );
        counts
    }

    /// A steady read set writes no edge: each of `frames` refreshes
    /// runs `tick` first, builds, and writes no read edge.
    ///
    /// Warm-up: none. The readers' first runs are the caller's.
    ///
    /// # Panics
    ///
    /// On the first refresh that builds nothing or writes an edge.
    pub fn assert_no_edge_writes(&mut self, frames: u32, mut tick: impl FnMut(&mut Self)) {
        for frame in 0..frames {
            tick(self);
            let step = self.step();
            assert!(
                step.builds >= 1 && step.visits.edge_writes() == 0,
                "edge floor: tick {frame} of {frames} wrote {} edges: {step:?}",
                step.visits.edge_writes()
            );
        }
    }

    /// Layout in proportion to change: each of `frames` refreshes runs
    /// `tick` first, builds, and counts at most `measures` Measure visits,
    /// and at most `children` commits answered by a committed entry and at
    /// most `children` children placed (the children of the nodes that
    /// ran, a named cost).
    ///
    /// Warm-up: none. Every tick's frame is held to the bounds.
    ///
    /// # Panics
    ///
    /// On the first refresh that builds nothing or counts past a bound.
    pub fn assert_layout(
        &mut self,
        frames: u32,
        measures: u64,
        children: u64,
        mut tick: impl FnMut(&mut Self),
    ) {
        for frame in 0..frames {
            tick(self);
            let step = self.step();
            let visits = step.visits;
            assert!(
                step.builds >= 1,
                "layout floor: tick {frame} of {frames} built no frame: {step:?}"
            );
            assert!(
                visits.lane(MEASURE) <= measures
                    && visits.layout_hits() <= children
                    && visits.placements() <= children,
                "layout floor: tick {frame} of {frames} counted {} Measure visits (bound \
                 {measures}), {} hits and {} placements (bound {children}): {visits:?}",
                visits.lane(MEASURE),
                visits.layout_hits(),
                visits.placements()
            );
        }
    }

    /// Work in proportion to change: each of `frames` refreshes runs
    /// `tick` first, builds, and counts at most `bound` visits (node
    /// visits, memo runs and ingest calls together).
    ///
    /// Warm-up: none. Every tick's frame is held to the bound.
    ///
    /// # Panics
    ///
    /// On the first refresh that builds nothing or counts more than
    /// `bound`.
    pub fn assert_visits(&mut self, frames: u32, bound: u64, mut tick: impl FnMut(&mut Self)) {
        for frame in 0..frames {
            tick(self);
            let step = self.step();
            assert!(
                step.builds >= 1,
                "visit floor: tick {frame} of {frames} built no frame: {step:?}"
            );
            assert!(
                step.visits.total() <= bound,
                "visit floor: tick {frame} of {frames} counted {} visits, over the bound of \
                 {bound}: {:?}",
                step.visits.total(),
                step.visits
            );
        }
    }
}
