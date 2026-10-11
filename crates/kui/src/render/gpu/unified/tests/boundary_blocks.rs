//! A population retains its geometry in blocks: one per pipeline the slice
//! appended to, and one for its indices.

use std::time::Duration;

use super::*;
use crate::interaction::ElementId;
use crate::layout::{CornerRadii, Point, Rect};
use crate::render::primitives::{PathCommand, PathPrimitive, RectPrimitive};
use crate::render::{BoundaryCaptureId, BoundarySlice};
use crate::style::{Color, Stroke};

/// The four vertex buffers, in [`GeometryPipeline::ALL`] order, and the
/// index buffer.
const BUFFERS: [&str; 5] = ["unified", "rounded rect", "line", "path", "index"];

pub(super) fn gpu() -> Option<test_gpu_fixture::TestGpuFixture> {
    let fixture = test_gpu_fixture::TestGpuFixture::try_new();
    if fixture.is_none() {
        eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
    }
    fixture
}

/// One primitive at `(x, y)`: [`rect_at`], [`rounded_rect_at`], [`line_at`]
/// or [`path_at`].
type PrimitiveAt = fn(f32, f32) -> Primitive;

/// A red rect 20 px wide from `x` and 12 px high from `y`: one primitive of
/// the unified pipeline.
pub(super) fn rect_at(x: f32, y: f32) -> Primitive {
    Primitive::filled_rect(Rect::from_xywh(x, y, 20.0, 12.0), Color::RED)
}

/// A blue rect with rounded corners, 20 px wide from `x` and 10 px high
/// from `y`: one primitive of the rounded rect pipeline.
fn rounded_rect_at(x: f32, y: f32) -> Primitive {
    Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(x, y, 20.0, 10.0))
            .fill(Color::BLUE)
            .corner_radii(CornerRadii::all(3.0)),
    )
}

/// A blue line 20 px long from `x`, within the 12 px below `y`: one
/// primitive of the line pipeline.
fn line_at(x: f32, y: f32) -> Primitive {
    Primitive::line(
        Point::new(x, y + 6.0),
        Point::new(x + 20.0, y + 6.0),
        Stroke::new(Color::BLUE, 4.0),
    )
}

/// A red stroke of two segments, 20 px wide from `x` and 12 px high from
/// `y`: one primitive of the path pipeline.
pub(super) fn path_at(x: f32, y: f32) -> Primitive {
    Primitive::Path(
        PathPrimitive::new(vec![
            PathCommand::MoveTo(Point::new(x, y)),
            PathCommand::LineTo(Point::new(x + 20.0, y)),
            PathCommand::LineTo(Point::new(x + 10.0, y + 12.0)),
        ])
        .stroke(Stroke::new(Color::RED, 3.0)),
    )
}

/// A rect, a line and a path in a column from `x`: one primitive in each of
/// the unified, line and path pipelines, in the top 60 px of the frame.
pub(super) fn rect_line_path(x: f32) -> Vec<Primitive> {
    vec![rect_at(x, 10.0), line_at(x, 28.0), path_at(x, 46.0)]
}

/// [`rect_line_path`] and a rounded rect below it: a primitive in every
/// geometry pipeline, in the top 80 px of the frame.
fn every_pipeline_body(x: f32) -> Vec<Primitive> {
    let mut body = rect_line_path(x);
    body.push(rounded_rect_at(x, 66.0));
    body
}

/// `count` candles in a 1200 x 800 frame: a wick (a line) and a body (a
/// rect) each. The two pipelines alternate, so every primitive is a
/// segment of its own, as in a chart; and tessellating them allocates
/// nothing, which a path does.
fn candles(count: usize) -> Vec<Primitive> {
    (0..count)
        .flat_map(|candle| {
            let x = (candle % 100) as f32 * 12.0;
            let y = (candle / 100) as f32 * 24.0;
            [
                Primitive::line(
                    Point::new(x + 4.0, y),
                    Point::new(x + 4.0, y + 20.0),
                    Stroke::new(Color::BLUE, 1.0),
                ),
                Primitive::filled_rect(Rect::from_xywh(x + 1.0, y + 6.0, 6.0, 8.0), Color::RED),
            ]
        })
        .collect()
}

/// A cache-hit slice of a boundary of its own, over `range` of the stream.
pub(super) fn hit_slice(range: std::ops::Range<usize>) -> BoundarySlice {
    BoundarySlice {
        boundary_id: ElementId::next_unique(),
        capture_id: BoundaryCaptureId::next(),
        start: range.start,
        end: range.end,
        cache_hit: true,
        replay_delta: None,
    }
}

/// What a frame of `primitives` must look like: drawn by a renderer of its
/// own, with no boundary annotation at all.
///
/// That renderer leaves the device's error handler alone. A device has one
/// handler, and a test that counts the device's errors has installed its
/// own: an error of the reference frame is counted there, and so is every
/// error of the frames the test draws after it.
pub(super) fn reference(
    fixture: &test_gpu_fixture::TestGpuFixture,
    primitives: &[Primitive],
) -> Vec<u8> {
    let mut renderer = reference_renderer(fixture);
    let rgba = render_drift_frame(fixture, &mut renderer, primitives, &[]);
    assert!(
        rgba.chunks_exact(4).any(|pixel| pixel[3] != 0),
        "the reference frame paints something"
    );
    rgba
}

pub(super) fn assert_same_frame(got: &[u8], want: &[u8], context: &str) {
    if let Some(difference) = frame_difference(got, want) {
        panic!("{context}: {difference}");
    }
}

/// [`frame_difference`] for a frame composited from a raster snapshot of a
/// body with antialiased pixels: the pixels that are more than one step of a
/// channel from `want`.
///
/// The capture pass draws the retained vertices with the frame's pipelines,
/// a whole number of pixels from where the frame draws them, but through a
/// viewport of its own, and the coverage of an antialiased pixel can round
/// to the next step there. That is as far as the cause is known. What was
/// measured, on the four-pipeline body of the base vertex test below, in 60
/// processes of 12 renderers each: one pixel, (70, 58) at the lower end of
/// the path's stroke, had green and blue 21 in the frame and in the snapshot
/// in 55 processes, 21 in the frame and 22 in the snapshot in 3, and 22 in
/// both in 2. Every renderer of a process drew it the same way, and no other
/// pixel differed. A body of opaque pixels of one colour is compared exactly.
pub(super) fn frame_difference_beyond_a_step(got: &[u8], want: &[u8]) -> Option<String> {
    assert_eq!(got.len(), want.len(), "the frames are of one size");
    let width = DRIFT_VIEWPORT.0 as usize;
    let differing: Vec<usize> = got
        .chunks_exact(4)
        .zip(want.chunks_exact(4))
        .enumerate()
        .filter(|(_, (got, want))| {
            got.iter()
                .zip(*want)
                .any(|(got, want)| got.abs_diff(*want) > 1)
        })
        .map(|(index, _)| index)
        .collect();
    let first = *differing.first()?;
    Some(format!(
        "{} pixels differ by more than a step, the first at ({}, {}): got {:?}, want {:?}",
        differing.len(),
        first % width,
        first / width,
        &got[first * 4..first * 4 + 4],
        &want[first * 4..first * 4 + 4],
    ))
}

fn assert_same_frame_within_a_step(got: &[u8], want: &[u8], context: &str) {
    if let Some(difference) = frame_difference_beyond_a_step(got, want) {
        panic!("{context}: {difference}");
    }
}

/// The bytes allocated in each of [`BUFFERS`].
pub(super) fn allocated(renderer: &UnifiedRenderer) -> [usize; 5] {
    let buffers = &renderer.boundary_buffers;
    [
        buffers.unified.allocator.allocated(),
        buffers.rounded_rect.allocator.allocated(),
        buffers.line_aa.allocator.allocated(),
        buffers.path_aa.allocator.allocated(),
        buffers.index_allocator.allocated(),
    ]
}

/// The slots taken and the copies recorded into blocks since `since`.
fn slots_and_copies_since(renderer: &UnifiedRenderer, since: (u64, u64)) -> (u64, u64) {
    let now = slots_and_copies(renderer);
    (now.0 - since.0, now.1 - since.1)
}

fn slots_and_copies(renderer: &UnifiedRenderer) -> (u64, u64) {
    (
        renderer.boundary_buffers.slot_allocations,
        renderer.boundary_buffers.block_copies,
    )
}

/// The blocks of the retained entry of `id`, one of each of [`BUFFERS`]:
/// empty where the population took none.
fn blocks_of(renderer: &UnifiedRenderer, id: ElementId) -> [slot_allocator::SlotRange; 5] {
    let blocks = &renderer.boundary_geometry_cache[&id].blocks;
    [
        blocks.vertex[0],
        blocks.vertex[1],
        blocks.vertex[2],
        blocks.vertex[3],
        blocks.index,
    ]
}

/// A frame's transient geometry, kept from one call to the next as the
/// renderer keeps its own: only the first call allocates it.
#[derive(Default)]
struct Scratch {
    vertices: Vec<UnifiedVertex>,
    rounded_rect_vertices: Vec<RoundedRectVertex>,
    line_aa_vertices: Vec<LineAAVertex>,
    path_aa_vertices: Vec<PathAAVertex>,
    indices: Vec<u32>,
    batches: Vec<DrawBatch>,
}

impl Scratch {
    /// Offer `slice` to the boundary path at the start of a frame's
    /// geometry. Returns what the call allocated on the heap.
    fn offer(
        &mut self,
        renderer: &mut UnifiedRenderer,
        slice: &BoundarySlice,
        primitives: &[Primitive],
        viewport: Size,
    ) -> crate::alloc_counter::AllocSnapshot {
        self.vertices.clear();
        self.rounded_rect_vertices.clear();
        self.line_aa_vertices.clear();
        self.path_aa_vertices.clear();
        self.indices.clear();
        self.batches.clear();
        let cache_version =
            boundary_cache::CacheVersion::new(viewport, 1.0, renderer.atlas.generation());
        let white_uv = renderer.atlas.white_uv();
        let before = crate::alloc_counter::thread_snapshot();
        let handled = renderer.try_handle_boundary_slice(
            slice,
            primitives,
            white_uv,
            1.0,
            UnifiedVertex::NO_CLIP,
            viewport,
            &mut self.vertices,
            &mut self.rounded_rect_vertices,
            &mut self.line_aa_vertices,
            &mut self.path_aa_vertices,
            &mut self.indices,
            &mut self.batches,
            cache_version,
        );
        let allocated = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(handled, "a cache-hit slice of plain geometry is handled");
        allocated
    }
}

// ---------- What is kept once per pipeline ----------

/// Blocks, vertex counts and base vertices are kept in arrays with one
/// place per pipeline: each pipeline has a place of its own there, and its
/// stride is the size of the vertices its tessellators write.
#[test]
fn every_pipeline_has_a_slot_of_its_own_and_the_stride_of_its_vertices() {
    for (slot, pipeline) in GeometryPipeline::ALL.into_iter().enumerate() {
        assert_eq!(pipeline.slot(), slot, "{pipeline:?}");
    }
    assert_eq!(
        GeometryPipeline::ALL.map(GeometryPipeline::vertex_stride),
        [
            std::mem::size_of::<UnifiedVertex>(),
            std::mem::size_of::<RoundedRectVertex>(),
            std::mem::size_of::<LineAAVertex>(),
            std::mem::size_of::<PathAAVertex>(),
        ]
    );
}

// ---------- What a population takes and copies ----------

/// A population takes one slot in the vertex buffer of each pipeline its
/// slice appended to, and one in the index buffer, and the frame's encoder
/// fills each with one copy from the frame's own buffers: five slots and
/// five copies at the most, however many segments it retains.
#[test]
fn a_population_takes_one_block_per_pipeline_and_one_for_its_indices() {
    let Some(fixture) = gpu() else { return };
    // The body, the segments it retains and the pipelines it draws with.
    let cases = [
        ("one line", heavy_chart_scene_body(1), 1, 1),
        ("a run of lines and a rect", heavy_chart_scene_body(9), 2, 2),
        ("256 chart primitives", heavy_chart_scene_body(256), 207, 3),
        (
            "the heavy chart scene",
            heavy_chart_scene_body(3_840),
            3_168,
            3,
        ),
        ("every pipeline", every_pipeline_body(10.0), 4, 4),
    ];
    for (what, body, segments, pipelines) in cases {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        let slice = hit_slice_over(&body);
        let (texture, view) = scissor_test_target(&fixture, 1200, 800);
        let frame = |renderer: &mut UnifiedRenderer| {
            let before = slots_and_copies(renderer);
            render_scissor_test_frame(
                &fixture,
                renderer,
                &texture,
                &view,
                &body,
                std::slice::from_ref(&slice),
                CHART_VIEWPORT,
            );
            slots_and_copies_since(renderer, before)
        };

        let populating = frame(&mut renderer);
        assert_eq!(
            renderer.boundary_geometry_cache[&slice.boundary_id]
                .segments
                .len(),
            segments,
            "{what}"
        );
        assert_eq!(
            populating,
            (pipelines + 1, pipelines + 1),
            "{what}: a slot and a copy for each pipeline, and one of each for the indices"
        );
        assert!(populating.0 <= 5 && populating.1 <= 5, "{what}");
        let taken = blocks_of(&renderer, slice.boundary_id)
            .iter()
            .filter(|block| !block.is_empty())
            .count() as u64;
        assert_eq!(taken, pipelines + 1, "{what}: the blocks the entry owns");

        assert_eq!(
            frame(&mut renderer),
            (0, 0),
            "{what}: a replay takes nothing and copies nothing"
        );
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

// ---------- Every way an entry goes returns its blocks ----------

/// An entry owns up to five blocks, and each way it can go must return all
/// of them: a block left allocated is lost, because nothing names it any
/// more. The body draws with every pipeline, so the entry holds a block in
/// every buffer. A second boundary stays retained through the routes that
/// drop one entry, and its bytes must be what is left.
#[test]
fn every_way_an_entry_is_dropped_returns_all_its_blocks() {
    let Some(fixture) = gpu() else { return };
    let viewport = Size::new(200.0, 100.0);
    for route in [
        "dropped by id",
        "left out of a frame",
        "re-captured in a skipped frame",
        "a hit of another capture",
        "populated again under another cache version",
        "a cache-version drift",
        "exhausted buffers",
    ] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        let kept_body = every_pipeline_body(150.0);
        let kept = hit_slice_over(&kept_body);
        assert!(offer_boundary(&mut renderer, &kept, &kept_body, viewport));
        let with_one = allocated(&renderer);
        let body = every_pipeline_body(60.0);
        let subject = hit_slice_over(&body);
        assert!(offer_boundary(&mut renderer, &subject, &body, viewport));
        let with_both = allocated(&renderer);
        for (buffer, (both, one)) in BUFFERS.iter().zip(with_both.iter().zip(&with_one)) {
            assert!(
                both > one && *one > 0,
                "{route}: each entry holds a block in the {buffer} buffer"
            );
        }
        // The frame that populated both ends here. What follows is a
        // later frame, which has drawn from neither entry.
        renderer.finalize_frame();

        let (left, subject_retained) = match route {
            "dropped by id" => {
                renderer.drop_boundary_entry(subject.boundary_id);
                (with_one, false)
            }
            "left out of a frame" => {
                // The next frame shows only the boundary that stays.
                assert!(offer_boundary(&mut renderer, &kept, &kept_body, viewport));
                renderer.finalize_frame();
                (with_one, false)
            }
            "re-captured in a skipped frame" => {
                renderer.note_skipped_frame(&[BoundarySlice {
                    capture_id: BoundaryCaptureId::next(),
                    cache_hit: false,
                    ..subject
                }]);
                (with_one, false)
            }
            "a hit of another capture" => {
                // With no budget the stale entry is dropped and its
                // population deferred.
                renderer.set_population_budget(Duration::ZERO);
                let recaptured = BoundarySlice {
                    capture_id: BoundaryCaptureId::next(),
                    ..subject
                };
                assert!(offer_boundary(&mut renderer, &recaptured, &body, viewport));
                (with_one, false)
            }
            "populated again under another cache version" => {
                // The entry is of the old version, which is neither a hit
                // nor stale: the population finds it and replaces it.
                let wider = Size::new(208.0, 100.0);
                assert!(offer_boundary(&mut renderer, &subject, &body, wider));
                (with_both, true)
            }
            "a cache-version drift" => {
                render_frame_at_width(&fixture, &mut renderer, &[], &[], 208);
                ([0; 5], false)
            }
            "exhausted buffers" => {
                renderer.boundary_buffers.fill_for_test();
                let other_body = every_pipeline_body(10.0);
                let other = hit_slice_over(&other_body);
                assert!(offer_boundary(&mut renderer, &other, &other_body, viewport));
                ([0; 5], false)
            }
            _ => unreachable!(),
        };
        assert_eq!(allocated(&renderer), left, "{route}");
        assert_eq!(
            renderer
                .boundary_geometry_cache
                .contains_key(&subject.boundary_id),
            subject_retained,
            "{route}"
        );
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

// ---------- A segment draws from its block with a signed base vertex ----------

/// The indices of a slice are retained as they were tessellated: each is
/// the place of a vertex in its pipeline's buffer of that frame. The slice's
/// vertices began `pre_count` vertices into that buffer and now begin at
/// its block, so every segment of the pipeline draws with the base vertex
/// `block start - pre_count`. That is negative whenever the frame held more
/// of that pipeline before the slice than the boundary buffer holds before
/// the block.
///
/// The slice under test draws with every pipeline and follows four
/// uncached primitives of one of them, so that pipeline's base is negative.
/// Populated into empty buffers, the other three start at zero in both;
/// behind a retained boundary they start after its blocks, with nothing
/// before them in the frame, so their bases are positive, and no block of
/// the slice starts at zero, the index block included. Each pipeline is the
/// crowded one in turn: each has vertices of a size of its own (36, 100, 44
/// and 32 bytes), and a base vertex counts in those. The frame that
/// populates draws from the frame's own buffers, the three after it from
/// the blocks. The third of those reaches the promotion threshold, so its
/// capture pass draws the body's raster snapshot from the blocks as well,
/// with the same base vertices, and a fifth frame composites that snapshot.
#[test]
fn a_block_that_starts_before_its_slice_did_draws_with_a_negative_base_vertex() {
    let Some(fixture) = gpu() else { return };
    for behind_another in [false, true] {
        let crowds: [(GeometryPipeline, PrimitiveAt); 4] = [
            (GeometryPipeline::Unified, rect_at),
            (GeometryPipeline::RoundedRect, rounded_rect_at),
            (GeometryPipeline::LineAA, line_at),
            (GeometryPipeline::PathAA, path_at),
        ];
        for (crowded, one_of) in crowds {
            let context = format!(
                "{crowded:?} crowded, {}",
                if behind_another {
                    "behind another boundary"
                } else {
                    "into empty buffers"
                }
            );
            let (mut renderer, errors) = renderer_with_error_counter(&fixture);
            renderer.set_population_budget(Duration::MAX);
            let mut primitives = Vec::new();
            let mut slices = Vec::new();
            if behind_another {
                // Its pipelines come in another order than the subject's,
                // so neither's indices draw the other's body.
                let mut other = every_pipeline_body(150.0);
                other.reverse();
                // A part far outside the frame makes it too large for a
                // raster snapshot: every frame replays its geometry, as
                // every frame replays the subject's.
                other.push(rect_at(1.0e6, 10.0));
                primitives.extend(other);
                slices.push(hit_slice(0..primitives.len()));
                // Populated in a frame of its own: its blocks are the
                // first in every buffer, and later frames replay them.
                render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
            }
            // Four primitives of one pipeline, drawn uncached before the
            // subject, in a row below it.
            for step in 0..4 {
                primitives.push(one_of(10.0 + 25.0 * step as f32, 82.0));
            }
            let start = primitives.len();
            // The subject stands on an opaque backing that reaches past
            // all of it. A snapshot is cut to its body's paint bounds, and
            // those leave out what a primitive paints outside its own: a
            // path's are the box of its points, without its stroke, and an
            // antialiased edge fades a pixel past them. Composited, a body
            // that ended in the path would lose that part of the stroke.
            // The backing shares the rect's segment.
            primitives.push(Primitive::filled_rect(
                Rect::from_xywh(52.0, 4.0, 36.0, 76.0),
                Color::rgb(0x20, 0x20, 0x20),
            ));
            primitives.extend(every_pipeline_body(60.0));
            let subject = hit_slice(start..primitives.len());
            slices.push(subject);
            let want = reference(&fixture, &primitives);

            for frame in [
                "the populating frame",
                "the first replay",
                "the second replay",
                "the third replay",
            ] {
                let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
                assert_same_frame(&got, &want, &format!("{context}: {frame}"));
            }
            let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
            assert_same_frame_within_a_step(
                &got,
                &want,
                &format!("{context}: composited from the snapshot"),
            );
            assert_eq!(
                renderer.boundary_populations,
                1 + u64::from(behind_another),
                "{context}: populated once and replayed from then on"
            );
            assert!(
                renderer.boundary_raster_cache.contains(subject.boundary_id),
                "{context}: the third replay's capture pass drew the snapshot from the blocks"
            );
            assert_eq!(
                renderer
                    .scratch_batches
                    .iter()
                    .filter(|batch| matches!(batch, DrawBatch::RasterCacheComposite { .. }))
                    .count(),
                1,
                "{context}: the last frame composites the subject's snapshot"
            );

            let entry = &renderer.boundary_geometry_cache[&subject.boundary_id];
            let pipelines: Vec<GeometryPipeline> = entry
                .segments
                .iter()
                .map(|segment| segment.pipeline)
                .collect();
            assert_eq!(
                pipelines,
                [
                    GeometryPipeline::Unified,
                    GeometryPipeline::LineAA,
                    GeometryPipeline::PathAA,
                    GeometryPipeline::RoundedRect,
                ],
                "{context}: a segment in each pipeline"
            );
            for segment in &entry.segments {
                let sign = if segment.pipeline == crowded {
                    -1
                } else {
                    i32::from(behind_another)
                };
                assert_eq!(segment.base_vertex.signum(), sign, "{context}: {segment:?}");
                assert_eq!(
                    segment.first_index > 0,
                    behind_another || segment.pipeline != GeometryPipeline::Unified,
                    "{context}: {segment:?}"
                );
            }
            if behind_another {
                let blocks = blocks_of(&renderer, subject.boundary_id);
                for (buffer, block) in BUFFERS.iter().zip(blocks) {
                    assert!(
                        block.start > 0,
                        "{context}: the {buffer} block follows the other boundary's"
                    );
                }
            }
            assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
        }
    }
}

// ---------- A re-capture allocates no segment list ----------

/// A boundary that is captured again populates again, and that population
/// must not allocate its segment list: the list of the entry that went is
/// kept for it. Each real way an entry goes is followed by a population of
/// the same body here, and the list it ends up with must have the capacity
/// it had, with nothing allocated on the heap by the whole call. (The
/// capacity alone would also be that of a new list of the same length, and
/// its address that of a list freed and allocated again.)
///
/// Every population's frame is ended as a rendered one is: its copies are
/// recorded and it is finalized. So each route finds an entry that can be
/// replayed and that the frame it goes in has not used, but for the one that
/// captures the boundary again within the frame that populated it, whose
/// entry still waits for its copies.
///
/// The call is the tessellation and the population. Lines and rects
/// tessellate without allocating, and the population takes its blocks from
/// allocators that hold them and queues its copies in a list the renderer
/// keeps: after the first population there is nothing left to allocate.
#[test]
fn a_recapture_allocates_no_segment_list() {
    const IN_THE_FRAME_THAT_POPULATED: &str =
        "a hit of another capture in the frame that populated";

    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let body = candles(1_500);
    let mut slice = hit_slice_over(&body);
    let mut scratch = Scratch::default();
    let mut viewport = CHART_VIEWPORT;
    let end_frame = |renderer: &mut UnifiedRenderer| {
        submit_queued_copies(renderer);
        renderer.finalize_frame();
    };
    let draw_nothing = |renderer: &mut UnifiedRenderer, viewport: Size| {
        let (texture, view) = scissor_test_target(&fixture, 1216, 800);
        render_scissor_test_frame(&fixture, renderer, &texture, &view, &[], &[], viewport);
    };

    scratch.offer(&mut renderer, &slice, &body, viewport);
    end_frame(&mut renderer);
    let (segments, capacity) = {
        let list = &renderer.boundary_geometry_cache[&slice.boundary_id].segments;
        (list.len(), list.capacity())
    };
    assert_eq!(segments, 3_000);
    let list_bytes = segments * std::mem::size_of::<boundary_cache::CachedSegment>();

    for route in [
        "a hit of another capture",
        IN_THE_FRAME_THAT_POPULATED,
        "left out of a frame and back",
        "re-captured in a skipped frame",
        "another cache version",
        "a cache-version drift",
        "exhausted buffers",
    ] {
        assert!(
            !renderer.boundary_geometry_cache[&slice.boundary_id].copies_pending,
            "{route}: the entry holds its bytes"
        );
        match route {
            "a hit of another capture" => slice.capture_id = BoundaryCaptureId::next(),
            IN_THE_FRAME_THAT_POPULATED => {
                // The frame populates the boundary, and a second slice of
                // it is of yet another capture.
                slice.capture_id = BoundaryCaptureId::next();
                scratch.offer(&mut renderer, &slice, &body, viewport);
                assert!(
                    renderer.boundary_geometry_cache[&slice.boundary_id].copies_pending,
                    "{route}: the entry waits for its copies"
                );
                slice.capture_id = BoundaryCaptureId::next();
            }
            "left out of a frame and back" => renderer.finalize_frame(),
            "re-captured in a skipped frame" => {
                slice.capture_id = BoundaryCaptureId::next();
                renderer.note_skipped_frame(&[BoundarySlice {
                    cache_hit: false,
                    ..slice
                }]);
            }
            "another cache version" => viewport = Size::new(1208.0, 800.0),
            "a cache-version drift" => {
                viewport = Size::new(1216.0, 800.0);
                draw_nothing(&mut renderer, viewport);
            }
            "exhausted buffers" => {
                renderer.boundary_buffers.fill_for_test();
                let other_body = one_rect_body(0.0, Color::RED);
                let other = hit_slice_over(&other_body);
                assert!(offer_boundary(&mut renderer, &other, &other_body, viewport));
                // The frame that found them exhausted retains nothing
                // more: the boundary comes back in the next one, here
                // after a frame that draws nothing.
                draw_nothing(&mut renderer, viewport);
            }
            _ => unreachable!(),
        }
        let dropped_by_the_population = [
            "a hit of another capture",
            IN_THE_FRAME_THAT_POPULATED,
            "another cache version",
        ];
        if !dropped_by_the_population.contains(&route) {
            assert!(
                !renderer
                    .boundary_geometry_cache
                    .contains_key(&slice.boundary_id),
                "{route}: the entry went before the population"
            );
        }
        let populations = renderer.boundary_populations;
        let allocated = scratch.offer(&mut renderer, &slice, &body, viewport);
        assert_eq!(
            renderer.boundary_populations,
            populations + 1,
            "{route}: populated again"
        );
        let list = &renderer.boundary_geometry_cache[&slice.boundary_id].segments;
        assert_eq!(list.len(), segments, "{route}");
        assert_eq!(
            list.capacity(),
            capacity,
            "{route}: the list the population was given"
        );
        assert_eq!(
            (allocated.allocs, allocated.alloc_bytes),
            (0, 0),
            "{route}: allocations and bytes allocated by the population, whose segment list \
             takes {list_bytes} bytes"
        );
        end_frame(&mut renderer);
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- Exhaustion part-way through a population ----------

/// A population takes all its blocks before a copy into them is queued. When
/// a buffer is exhausted after some of the blocks were taken, those go back,
/// nothing is copied, and the slice is drawn from the frame's own buffers. The
/// whole cache is then dropped to reclaim room, as on any exhaustion: the
/// boundary replayed earlier in the frame still draws from its blocks,
/// which no later population of the frame was given.
#[test]
fn a_population_that_finds_a_buffer_exhausted_part_way_copies_nothing() {
    let Some(fixture) = gpu() else { return };
    for (exhausted, blocks_taken) in [("the path buffer", 2), ("the index buffer", 3)] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        let mut primitives = rect_line_path(150.0);
        let replayed = hit_slice(0..primitives.len());
        render_drift_frame(&fixture, &mut renderer, &primitives, &[replayed]);
        let start = primitives.len();
        primitives.extend(rect_line_path(60.0));
        let slices = [replayed, hit_slice(start..primitives.len())];
        let want = reference(&fixture, &primitives);

        if exhausted == "the path buffer" {
            renderer
                .boundary_buffers
                .fill_vertex_for_test(GeometryPipeline::PathAA);
        } else {
            renderer.boundary_buffers.fill_index_for_test();
        }
        let before = slots_and_copies(&renderer);
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
        assert_same_frame(&got, &want, &format!("{exhausted}: the exhausted frame"));
        assert_eq!(
            slots_and_copies_since(&renderer, before),
            (blocks_taken, 0),
            "{exhausted}: the blocks before it were taken, and nothing was copied"
        );
        assert!(renderer.boundary_geometry_cache.is_empty(), "{exhausted}");
        assert_eq!(allocated(&renderer), [0; 5], "{exhausted}");

        // The room is back: both boundaries populate and replay.
        for frame in ["the frame after", "its replay"] {
            let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
            assert_same_frame(&got, &want, &format!("{exhausted}: {frame}"));
            assert_eq!(renderer.boundary_geometry_cache.len(), 2, "{exhausted}");
        }
        assert_eq!(renderer.boundary_populations, 3, "{exhausted}");
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

/// Exhaustion returns every block to its allocator, those of a boundary the
/// frame has already replayed included, and that boundary's batches draw
/// what the blocks hold when the frame is submitted. A population later in
/// the same frame would be given those blocks and write another boundary's
/// geometry into them. So a frame that found a buffer exhausted retains
/// nothing more: the slices after the exhausted one are drawn from the
/// frame's own buffers as it is, and populate in the next frame.
#[test]
fn a_frame_that_found_a_buffer_exhausted_populates_nothing_more() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    // Retained in a frame of its own: the first block of every buffer its
    // body draws with.
    let mut primitives = rect_line_path(150.0);
    let replayed = hit_slice(0..primitives.len());
    render_drift_frame(&fixture, &mut renderer, &primitives, &[replayed]);
    // The slice that finds the path buffer exhausted, and one after it with
    // a body of the replayed one's shape: its blocks would be the ones the
    // exhaustion returned, to the byte.
    let start = primitives.len();
    primitives.extend(rect_line_path(60.0));
    let exhausting = hit_slice(start..primitives.len());
    let start = primitives.len();
    primitives.extend(rect_line_path(105.0));
    let later = hit_slice(start..primitives.len());
    let slices = [replayed, exhausting, later];
    let want = reference(&fixture, &primitives);

    renderer
        .boundary_buffers
        .fill_vertex_for_test(GeometryPipeline::PathAA);
    let before = slots_and_copies(&renderer);
    let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
    assert_same_frame(&got, &want, "the exhausted frame");
    assert_eq!(
        slots_and_copies_since(&renderer, before),
        (2, 0),
        "the slice after the exhausted one took no block and copied nothing"
    );
    assert!(renderer.boundary_geometry_cache.is_empty());
    assert_eq!(allocated(&renderer), [0; 5]);
    assert_eq!(
        renderer.boundary_populations, 1,
        "the exhausted frame retained nothing"
    );

    // That frame is over: all three populate in the next one, and replay.
    for frame in ["the frame after", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
        assert_same_frame(&got, &want, frame);
        assert_eq!(renderer.boundary_geometry_cache.len(), 3, "{frame}");
    }
    assert_eq!(renderer.boundary_populations, 4);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// One frame of `primitives` into a [`DRIFT_VIEWPORT`] target of its own,
/// submitted and not finalized: what a caller that only renders does, as
/// the pixel harness of kui-test.
pub(super) fn render_frame_without_finalize(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
    slices: &[BoundarySlice],
) -> Vec<u8> {
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(fixture, width, height);
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui boundary blocks test encoder"),
        });
    renderer.render(
        &mut encoder,
        &view,
        &texture,
        primitives,
        Size::new(width as f32, height as f32),
        1.0,
        None,
        slices,
    );
    fixture.queue.submit(std::iter::once(encoder.finish()));
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    read_target_rgba(fixture, &texture, width, height)
}

/// A frame that found a buffer exhausted retains nothing more, and the
/// next frame does again, whether or not its caller finalized the one
/// before. A renderer that is only ever asked to render would otherwise
/// retain nothing for the rest of its life once one frame had exhausted
/// its buffers.
#[test]
fn the_frame_after_an_exhausted_one_populates_without_a_finalize() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let primitives = rect_line_path(60.0);
    let slices = [hit_slice(0..primitives.len())];
    let want = reference(&fixture, &primitives);

    renderer.boundary_buffers.fill_for_test();
    let got = render_frame_without_finalize(&fixture, &mut renderer, &primitives, &slices);
    assert_same_frame(&got, &want, "the exhausted frame");
    assert_eq!(renderer.boundary_populations, 0);
    assert_eq!(
        allocated(&renderer),
        [0; 5],
        "the exhaustion returned every block"
    );

    for frame in ["the frame after", "its replay"] {
        let got = render_frame_without_finalize(&fixture, &mut renderer, &primitives, &slices);
        assert_same_frame(&got, &want, frame);
        assert_eq!(renderer.boundary_populations, 1, "{frame}");
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- A buffer that grows part-way through a population ----------

/// A population's blocks are all taken before any is written, so a buffer
/// can grow between two of them. Growth keeps every slot where it was: the
/// blocks taken before it, the blocks of the boundary populated before
/// this one (written, or still queued when both populate in one frame),
/// and the block that made it grow. Here the unified buffer has room for
/// both boundaries and the line buffer does not, so the second population
/// grows a buffer after it took its first block.
#[test]
fn a_buffer_that_grows_part_way_through_a_population_keeps_every_block() {
    const CAPACITY: usize = 512;

    let Some(fixture) = gpu() else { return };
    for one_frame in [false, true] {
        let context = if one_frame {
            "both populated in one frame"
        } else {
            "populated in two frames"
        };
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        renderer.boundary_buffers =
            boundary_buffers::BoundaryBufferSet::with_initial_capacity(&fixture.device, CAPACITY);
        let mut primitives = rect_line_path(150.0);
        let first = hit_slice(0..primitives.len());
        let start = primitives.len();
        primitives.extend(rect_line_path(60.0));
        // Three more lines: with the first boundary's, more than the line
        // buffer holds.
        for step in 0..3 {
            primitives.push(line_at(60.0, 64.0 + 8.0 * step as f32));
        }
        let second = hit_slice(start..primitives.len());
        let want = reference(&fixture, &primitives);

        if !one_frame {
            // The first boundary alone, in a frame of its own: the stream
            // up to its end.
            render_drift_frame(&fixture, &mut renderer, &primitives[..start], &[first]);
            assert_eq!(
                renderer.boundary_buffers.line_aa.capacity_bytes, CAPACITY,
                "{context}: the first boundary fits the line buffer"
            );
        }
        for frame in ["the populating frame", "the first replay", "the second"] {
            let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[first, second]);
            assert_same_frame(&got, &want, &format!("{context}: {frame}"));
        }
        assert_eq!(renderer.boundary_populations, 2, "{context}");
        let buffers = &renderer.boundary_buffers;
        assert_eq!(
            buffers.unified.capacity_bytes, CAPACITY,
            "{context}: the unified buffer, whose block is taken first, held both"
        );
        assert!(
            buffers.line_aa.capacity_bytes > CAPACITY,
            "{context}: the line buffer grew for the second population"
        );
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

/// A population a buffer had to grow for is retained like any other, and is
/// no sample of what one costs: it also paid for a new buffer and a copy of
/// the old one into it, which the next population of its size does not. The
/// gate here is one the next sample teaches: any measured population of one
/// rect lowers its fixed rate by the full step, one eighth.
#[test]
fn a_population_a_buffer_grew_for_teaches_the_gate_nothing() {
    use population_gate::UploadCost;

    /// Room for the vertices of one rect (144 bytes), not for those of two.
    const CAPACITY: usize = 256;

    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.boundary_buffers =
        boundary_buffers::BoundaryBufferSet::with_initial_capacity(&fixture.device, CAPACITY);
    let cost = A_QUARTER_OF_AN_HOUR;
    let sampled = UploadCost {
        fixed_ns: cost.fixed_ns * 0.875,
        ..cost
    };
    // Populate a boundary of one rect at `x`, with the gate at `cost`:
    // what the gate estimates with afterwards, and the unified buffer's
    // capacity.
    let mut populate = |x: f32| {
        renderer.population_gate = a_gate_the_next_sample_teaches(Duration::MAX);
        let body = one_rect_body(x, Color::RED);
        let slice = hit_slice_over(&body);
        let populations = renderer.boundary_populations;
        assert!(offer_boundary(
            &mut renderer,
            &slice,
            &body,
            Size::new(200.0, 100.0)
        ));
        assert_eq!(renderer.boundary_populations, populations + 1, "retained");
        (
            renderer.population_gate.cost(),
            renderer.boundary_buffers.unified.capacity_bytes,
        )
    };

    assert_eq!(
        populate(0.0),
        (sampled, CAPACITY),
        "a population that fits the buffers is a sample"
    );
    let (learned, capacity) = populate(100.0);
    assert!(
        capacity > CAPACITY,
        "the unified buffer grew for the second rect"
    );
    assert_eq!(learned, cost, "a population a buffer grew for is no sample");
    assert_eq!(
        populate(50.0),
        (sampled, capacity),
        "the next one fits the grown buffer: a sample again"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// The gate's clock is read around a population's work only for a
/// population the gate is handed. One a buffer grew for is not handed over,
/// and that is known once its blocks are taken: the clock was read to gate
/// it and before its blocks were taken, and it is not read for it again. One
/// that is handed over reads it three times more: once its blocks and
/// segments are there, and on either side of the recording of its copies.
/// The gate learns from fewer than it is handed: the first population here
/// is a renderer's first, which teaches it nothing.
#[test]
fn the_clock_is_read_around_a_population_s_work_only_for_a_sample() {
    /// Room for the vertices of one rect (144 bytes), not for those of two.
    const CAPACITY: usize = 256;

    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.boundary_buffers =
        boundary_buffers::BoundaryBufferSet::with_initial_capacity(&fixture.device, CAPACITY);
    renderer.set_population_budget(Duration::MAX);
    // Populate a boundary of one rect at `x`: how many times the gate's
    // clock was read for it, and the unified buffer's capacity.
    let mut populate = |x: f32| {
        let body = one_rect_body(x, Color::RED);
        let slice = hit_slice_over(&body);
        let (populations, reads) = (
            renderer.boundary_populations,
            renderer.population_gate.clock_reads(),
        );
        assert!(offer_boundary(
            &mut renderer,
            &slice,
            &body,
            Size::new(200.0, 100.0)
        ));
        assert_eq!(renderer.boundary_populations, populations + 1, "retained");
        (
            renderer.population_gate.clock_reads() - reads,
            renderer.boundary_buffers.unified.capacity_bytes,
        )
    };

    assert_eq!(
        populate(0.0),
        (5, CAPACITY),
        "handed to the gate: gated, and timed around its preparation and its copies"
    );
    let (reads, capacity) = populate(100.0);
    assert!(
        capacity > CAPACITY,
        "the unified buffer grew for the second rect"
    );
    assert_eq!(
        reads, 2,
        "not handed to the gate: gated, and timed no further than the taking of its blocks"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- A cacheable body tessellates to geometry batches only ----------

/// Only plain geometry is retained (`slice_is_cacheable`), and that
/// tessellates to `DrawBatch::Geometry` batches. Any other batch among a
/// population's would be a draw the replay cannot make, so it is a bug to
/// be told about, not a batch to leave out of the entry.
#[test]
#[cfg(debug_assertions)]
fn a_batch_that_is_not_geometry_in_a_population_is_reported() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, _errors) = renderer_with_error_counter(&fixture);
    // A frame that holds nothing yet.
    let pre = boundary_cache::SnapshotState {
        batch_len: 0,
        index_len: 0,
        vertex_counts: [0; 4],
    };
    let batches = [DrawBatch::BlurComposite {
        job_index: 0,
        dest_rect: [0.0, 0.0, 10.0, 10.0],
        scissor: None,
    }];
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        renderer.snapshot_boundary_to_gpu(&pre, &[], &[], &[], &[], &[], &batches)
    }));
    let panic = outcome.expect_err("the batch is not left out in silence");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message.contains("geometry batches only"),
        "the panic names the broken rule: {message}"
    );
}
