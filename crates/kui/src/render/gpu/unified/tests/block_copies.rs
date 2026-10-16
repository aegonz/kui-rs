//! A population's bytes reach its blocks by a copy on the GPU. The frame
//! that populates draws the slice from its own buffers, and its encoder
//! copies those bytes into the blocks before anything draws from them: the
//! entry is there before its bytes are.

use std::time::Duration;

use super::boundary_blocks::{
    allocated, assert_same_frame, gpu, hit_slice, path_at, rect_at, rect_line_path, reference,
    render_frame_without_finalize,
};
use super::*;
use crate::interaction::ElementId;
use crate::layout::Transform2D;
use crate::render::primitives::GroupPrimitive;
use crate::render::{BoundaryCaptureId, BoundarySlice};
use crate::style::Color;

/// How many of the last frame's batches draw from the frame's own buffers,
/// and how many from the boundary buffers.
fn transient_and_retained_batches(renderer: &UnifiedRenderer) -> (usize, usize) {
    let count = |wanted: fn(&DrawBatch) -> bool| {
        renderer
            .scratch_batches
            .iter()
            .filter(|batch| wanted(batch))
            .count()
    };
    (
        count(|batch| matches!(batch, DrawBatch::Geometry { .. })),
        count(|batch| matches!(batch, DrawBatch::BoundaryGeometry { .. })),
    )
}

// ---------- A frame that has no main pass ----------

/// A frame that tessellates its slices and then finds that its viewport
/// holds no pixel returns before its main pass, and its encoder carries
/// nothing. What it populated must go with it: the entries name blocks no
/// copy will fill, and the next frame would replay whatever those hold.
#[test]
fn a_frame_without_a_main_pass_retains_nothing_it_populated() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let primitives = rect_line_path(60.0);
    let slice = hit_slice(0..primitives.len());
    let want = reference(&fixture, &primitives);

    // A viewport without height: the slice is tessellated and populated,
    // and the frame ends there.
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(&fixture, width, height);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        &[slice],
        Size::new(width as f32, 0.0),
    );
    assert_eq!(renderer.boundary_populations, 1, "the frame populated");
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id),
        "the entry went with the frame that could not fill its blocks"
    );
    assert_eq!(allocated(&renderer), [0; 5], "and its blocks went back");
    assert_eq!(renderer.boundary_buffers.block_copies, 0);

    // The next frame has a viewport: it populates the boundary, and the
    // one after replays that.
    for frame in ["the frame after", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[slice]);
        assert_same_frame(&got, &want, frame);
    }
    assert_eq!(renderer.boundary_populations, 2);
    assert_eq!(
        renderer.boundary_buffers.block_copies, 4,
        "one population reached its blocks: three pipelines and the indices"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- A second slice of a boundary the frame has just populated ----------

/// The blocks of an entry populated in the current frame hold nothing until
/// the frame's encoder has run. A second slice of the same boundary in that
/// frame must not draw from them: it is tessellated into the frame's own
/// buffers, like the first, and it does not populate the boundary again.
/// From the next frame on both slices replay the one entry.
#[test]
fn a_second_slice_of_a_boundary_populated_in_the_frame_draws_from_the_frame_s_buffers() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    // The boundary is drawn twice: where it was captured, and DRIFT_X to
    // the right of that.
    let mut primitives = one_rect_body(0.0, Color::RED);
    primitives.extend(one_rect_body(0.0, Color::RED));
    let delta = Transform2D::translate(DRIFT_X, 0.0);
    let first = hit_slice(0..1);
    let second = BoundarySlice {
        start: 1,
        end: 2,
        replay_delta: Some(delta),
        ..first
    };
    let want = reference(
        &fixture,
        &[primitives[0].clone(), primitives[1].pre_transformed(&delta)],
    );

    let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[first, second]);
    assert_same_frame(&got, &want, "the populating frame");
    assert_eq!(
        transient_and_retained_batches(&renderer),
        (2, 0),
        "neither slice draws from blocks the encoder has yet to fill"
    );
    assert_eq!(renderer.boundary_populations, 1, "populated once");
    assert_eq!(
        renderer.boundary_buffers.block_copies, 2,
        "one population: its vertices and its indices"
    );

    for frame in ["the first replay", "the second replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[first, second]);
        assert_same_frame(&got, &want, frame);
        assert_eq!(
            transient_and_retained_batches(&renderer),
            (0, 2),
            "{frame}: both slices replay the entry"
        );
    }
    assert_eq!(renderer.boundary_populations, 1);
    assert_eq!(renderer.boundary_buffers.block_copies, 2);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A second slice of the boundary under a clip the entry populated in this
/// frame does not cover finds that entry stale, as it would one of an
/// earlier frame: the entry is dropped and the boundary populated again.
/// Nothing has drawn from the dropped entry's blocks, so its queued copies
/// go with it: only the population that replaced it reaches the encoder.
#[test]
fn an_entry_replaced_in_the_frame_that_populated_it_takes_its_copies_with_it() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    // The boundary's slice as it is recorded under a clip around its red
    // square, and under one around both squares.
    let red = one_rect_body(0.0, Color::RED);
    let mut both = red.clone();
    both.extend(one_rect_body(100.0, Color::BLUE));
    let primitives = [
        Primitive::Group(GroupPrimitive::with_primitives(red).clip(CLIP_OVER_RED)),
        Primitive::Group(GroupPrimitive::with_primitives(both).clip(CLIP_OVER_BOTH)),
    ];
    let narrow = hit_slice(0..1);
    let wide = BoundarySlice {
        start: 1,
        end: 2,
        ..narrow
    };

    let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &[narrow, wide]);
    assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Blue));
    assert_eq!(
        renderer.boundary_populations, 2,
        "populated under the narrow clip, and again under the wide one"
    );
    assert_eq!(
        renderer.boundary_buffers.block_copies, 2,
        "the copies of the population that was replaced were never made"
    );
    let retained = allocated(&renderer);

    // The entry holds the wide body, which covers both clips.
    let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &[narrow, wide]);
    assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Blue));
    assert_eq!(
        transient_and_retained_batches(&renderer),
        (0, 2),
        "each slice replays the one segment of the wide body"
    );
    assert_eq!(renderer.boundary_populations, 2);
    assert_eq!(renderer.boundary_buffers.block_copies, 2);
    assert_eq!(allocated(&renderer), retained);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- The copy reads the slice where the frame tessellated it ----------

/// A population deferred while its boundary drifts lands on a later frame,
/// with other content of the frame around the slice: a rect before it and
/// one after it in the slice's own pipeline, and a path after it in
/// another. The copy must read the slice's vertices and indices where this
/// frame put them, past what precedes them, and the frame after it must
/// still hold what followed the slice, which moved up when the slice left
/// the frame's buffers.
#[test]
fn a_population_admitted_after_its_boundary_drifted_is_copied_from_its_place_in_the_frame() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let primitives = vec![
        rect_at(10.0, 60.0),
        rect_at(10.0, 10.0),
        rect_at(40.0, 60.0),
        path_at(70.0, 60.0),
    ];
    let mut slice = hit_slice(1..2);
    let frames = [
        ("deferred", Duration::ZERO, 20.0),
        ("deferred again", Duration::ZERO, 40.0),
        ("the populating frame", Duration::MAX, 80.0),
        ("the first replay", Duration::MAX, 80.0),
        ("a replay further on", Duration::MAX, 110.0),
    ];
    for (index, (frame, budget, x)) in frames.into_iter().enumerate() {
        renderer.set_population_budget(budget);
        let delta = Transform2D::translate(x, 0.0);
        slice.replay_delta = Some(delta);
        let mut moved = primitives.clone();
        moved[1] = primitives[1].pre_transformed(&delta);
        let want = reference(&fixture, &moved);

        let copies = renderer.boundary_buffers.block_copies;
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[slice]);
        assert_same_frame(&got, &want, frame);
        assert_eq!(
            renderer
                .boundary_geometry_cache
                .contains_key(&slice.boundary_id),
            index >= 2,
            "{frame}"
        );
        assert_eq!(
            renderer.boundary_buffers.block_copies - copies,
            if index == 2 { 2 } else { 0 },
            "{frame}: the population copies its vertices and its indices, once"
        );
        let (_, retained) = transient_and_retained_batches(&renderer);
        assert_eq!(retained, usize::from(index >= 3), "{frame}");
    }
    assert_eq!(renderer.boundary_populations, 1);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- Buffers that grow in the frame that populates ----------

/// A copy is queued while the frame is tessellated and recorded when the
/// frame's buffers are final, so it must name the buffers of that moment.
/// Here every buffer on both sides is replaced in between: the boundary
/// buffers hold the first boundary and grow for the second, after the
/// first's copies were queued, and the frame's own buffers start with room
/// for one vertex and one index, and are replaced once the frame knows its
/// size.
#[test]
fn two_populations_in_one_frame_are_copied_between_the_buffers_that_grew_for_them() {
    /// Room for one boundary's rect (144 bytes) or its line (176 bytes),
    /// not for two.
    const CAPACITY: usize = 256;

    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    renderer.boundary_buffers =
        boundary_buffers::BoundaryBufferSet::with_initial_capacity(&fixture.device, CAPACITY);
    renderer.vertex_capacity = 1;
    renderer.vertex_buffer = UnifiedRenderer::create_vertex_buffer(&fixture.device, 1);
    renderer.line_aa_vertex_capacity = 1;
    renderer.line_aa_vertex_buffer =
        UnifiedRenderer::create_line_aa_vertex_buffer(&fixture.device, 1);
    renderer.path_aa_vertex_capacity = 1;
    renderer.path_aa_vertex_buffer =
        UnifiedRenderer::create_path_aa_vertex_buffer(&fixture.device, 1);
    renderer.index_capacity = 1;
    renderer.index_buffer = UnifiedRenderer::create_index_buffer(&fixture.device, 1);

    let mut primitives = rect_line_path(150.0);
    let first = hit_slice(0..primitives.len());
    let start = primitives.len();
    primitives.extend(rect_line_path(60.0));
    let second = hit_slice(start..primitives.len());
    let want = reference(&fixture, &primitives);

    for frame in ["the populating frame", "the first replay", "the second"] {
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[first, second]);
        assert_same_frame(&got, &want, frame);
        assert_eq!(renderer.boundary_geometry_cache.len(), 2, "{frame}");
        assert_eq!(
            renderer.boundary_buffers.block_copies, 8,
            "{frame}: two populations of three pipelines and their indices, copied once"
        );
    }
    assert_eq!(renderer.boundary_populations, 2);
    let buffers = &renderer.boundary_buffers;
    assert!(
        buffers.unified.capacity_bytes > CAPACITY && buffers.line_aa.capacity_bytes > CAPACITY,
        "the boundary buffers grew for the second population"
    );
    assert!(
        renderer.vertex_capacity > 1
            && renderer.line_aa_vertex_capacity > 1
            && renderer.path_aa_vertex_capacity > 1
            && renderer.index_capacity > 1,
        "the frame's own buffers were replaced after the copies were queued"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- Exhaustion in the frame that populates ----------

/// A population that finds a boundary buffer exhausted drops every entry
/// and returns every block, those of a boundary populated earlier in the
/// same frame included. That boundary's copies were only queued: they must
/// not be made, into blocks nothing owns any more. The slices after the
/// exhausted one stay in the frame's own buffers, and the next frame
/// populates all three.
#[test]
fn exhaustion_takes_the_copies_queued_before_it_and_populates_nothing_after_it() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    // A boundary of one rect, one that also draws a path, and one of one
    // rect again.
    let mut primitives = vec![rect_at(10.0, 10.0)];
    let before = hit_slice(0..1);
    primitives.extend([rect_at(60.0, 10.0), path_at(60.0, 46.0)]);
    let exhausting = hit_slice(1..3);
    primitives.push(rect_at(110.0, 10.0));
    let after = hit_slice(3..4);
    let slices = [before, exhausting, after];
    let want = reference(&fixture, &primitives);

    // Only the path buffer is full: the first boundary populates, and the
    // second takes its rect's block before it finds no room for its path.
    renderer
        .boundary_buffers
        .fill_vertex_for_test(GeometryPipeline::PathAA);
    let slots = renderer.boundary_buffers.slot_allocations;
    let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
    assert_same_frame(&got, &want, "the exhausted frame");
    assert_eq!(
        transient_and_retained_batches(&renderer).1,
        0,
        "every slice was drawn from the frame's own buffers"
    );
    assert_eq!(
        renderer.boundary_buffers.slot_allocations - slots,
        3,
        "two blocks for the first boundary and one for the second; none after it"
    );
    assert_eq!(renderer.boundary_populations, 1);
    assert!(renderer.boundary_geometry_cache.is_empty());
    assert_eq!(allocated(&renderer), [0; 5]);
    assert_eq!(
        renderer.boundary_buffers.block_copies, 0,
        "the copies queued for the first boundary went with its entry"
    );

    // The room is back: all three populate in the next frame, and replay.
    for frame in ["the frame after", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
        assert_same_frame(&got, &want, frame);
        assert_eq!(renderer.boundary_geometry_cache.len(), 3, "{frame}");
        assert_eq!(
            renderer.boundary_buffers.block_copies, 7,
            "{frame}: two blocks, three and two"
        );
    }
    assert_eq!(renderer.boundary_populations, 4);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- When a population can be replayed ----------

/// An entry can be replayed from the frame after the one that populated
/// it, whether or not the caller finalized that frame: a renderer that is
/// only ever asked to render (the pixel harness of kui-test is one) must
/// not find every entry it populates still waiting for its bytes.
#[test]
fn a_renderer_that_is_never_finalized_replays_from_the_frame_after_the_population() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let primitives = rect_line_path(60.0);
    let slices = [hit_slice(0..primitives.len())];
    let want = reference(&fixture, &primitives);

    let got = render_frame_without_finalize(&fixture, &mut renderer, &primitives, &slices);
    assert_same_frame(&got, &want, "the populating frame");
    assert_eq!(transient_and_retained_batches(&renderer), (3, 0));
    for frame in ["the first replay", "the second replay"] {
        let got = render_frame_without_finalize(&fixture, &mut renderer, &primitives, &slices);
        assert_same_frame(&got, &want, frame);
        assert_eq!(transient_and_retained_batches(&renderer), (0, 3), "{frame}");
    }
    assert_eq!(renderer.boundary_populations, 1);
    assert_eq!(renderer.boundary_buffers.block_copies, 4);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A population whose frame never reached its encoder is gone when the
/// next frame begins: nothing filled its blocks, and the copies it queued
/// name places in buffers of a frame that is over. Here the slice is
/// offered to the boundary path outside any frame, at the start of empty
/// buffers; in the frames that follow it stands behind four rects.
#[test]
fn a_population_no_encoder_took_is_gone_when_the_next_frame_begins() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let mut primitives: Vec<Primitive> = (0..4)
        .map(|step| rect_at(10.0 + 25.0 * step as f32, 82.0))
        .collect();
    let start = primitives.len();
    primitives.extend(rect_line_path(60.0));
    let slice = hit_slice(start..primitives.len());
    let want = reference(&fixture, &primitives);

    let (width, height) = DRIFT_VIEWPORT;
    assert!(offer_boundary_to_a_frame_left_open(
        &mut renderer,
        &slice,
        &primitives,
        Size::new(width as f32, height as f32),
    ));
    assert_eq!(renderer.boundary_populations, 1);
    assert!(
        renderer
            .boundary_geometry_cache
            .contains_key(&slice.boundary_id)
    );

    for frame in ["the frame after", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &primitives, &[slice]);
        assert_same_frame(&got, &want, frame);
    }
    assert_eq!(
        renderer.boundary_populations, 2,
        "populated again by a frame that copies it"
    );
    assert_eq!(renderer.boundary_buffers.block_copies, 4);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- A queued copy and the entry it fills ----------

/// What is done to the entry of a boundary whose copy is queued.
type LoseEntry = fn(&mut UnifiedRenderer, ElementId);

/// The ways a queued copy can be left without the entry that waits for it.
const ENTRIES_LOST_TO_THEIR_COPY: [(&str, LoseEntry); 3] = [
    ("the entry is gone", |renderer, id| {
        let entry = renderer
            .boundary_geometry_cache
            .remove(&id)
            .expect("populated");
        renderer.boundary_buffers.free_blocks(&entry.blocks);
    }),
    ("the entry has its bytes", |renderer, id| {
        let entry = renderer
            .boundary_geometry_cache
            .get_mut(&id)
            .expect("populated");
        entry.copies_pending = false;
    }),
    ("the entry is of other blocks", |renderer, id| {
        let entry = renderer
            .boundary_geometry_cache
            .get_mut(&id)
            .expect("populated");
        renderer.boundary_buffers.free_blocks(&entry.blocks);
        entry.blocks = boundary_buffers::BoundaryBlocks::EMPTY;
    }),
];

/// A renderer with the copy of one population queued, a sample for a gate
/// the next sample teaches, and `lose` done to the population's entry.
fn renderer_with_a_copy_without_its_entry(
    fixture: &test_gpu_fixture::TestGpuFixture,
    lose: fn(&mut UnifiedRenderer, ElementId),
) -> UnifiedRenderer {
    let (mut renderer, _errors) = renderer_with_error_counter(fixture);
    renderer.population_gate = a_gate_the_next_sample_teaches(Duration::MAX);
    let body = one_rect_body(0.0, Color::RED);
    let slice = hit_slice_over(&body);
    let (width, height) = DRIFT_VIEWPORT;
    assert!(offer_boundary_to_a_frame_left_open(
        &mut renderer,
        &slice,
        &body,
        Size::new(width as f32, height as f32),
    ));
    assert_eq!(renderer.scratch_population_copies.len(), 1);
    assert!(renderer.scratch_population_copies[0].sample.is_some());
    lose(&mut renderer, slice.boundary_id);
    renderer
}

/// A queued copy fills the blocks of an entry that waits for it: whatever
/// drops such an entry takes its copies out of the queue. A copy left without
/// that entry names blocks the allocators hold again, or have given to
/// another population, so it is a bug to be told about, not a copy to record.
///
/// A build with debug assertions panics on it. A build without them leaves
/// the copy out: nothing is written into blocks that are not its entry's,
/// and the gate learns nothing from a population that retained nothing. The
/// test profile keeps the assertions, so that half runs under a profile
/// that drops them (`--profile bench`).
#[test]
fn a_queued_copy_without_the_entry_that_waits_for_it_is_reported_or_left_out() {
    let Some(fixture) = gpu() else { return };
    for (case, lose) in ENTRIES_LOST_TO_THEIR_COPY {
        let mut renderer = renderer_with_a_copy_without_its_entry(&fixture, lose);
        let mut encoder = fixture
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            renderer.encode_population_copies(&mut encoder);
        }));
        if cfg!(debug_assertions) {
            let Err(panic) = outcome else {
                panic!("{case}: the copy is not recorded in silence");
            };
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or_default();
            assert!(
                message.contains("an entry that waits for it"),
                "{case}: the panic names the broken rule: {message}"
            );
        } else {
            assert!(outcome.is_ok(), "{case}: the copy is left out");
            assert!(renderer.scratch_population_copies.is_empty(), "{case}");
        }
        assert_eq!(renderer.boundary_buffers.block_copies, 0, "{case}");
        assert_eq!(
            renderer.population_gate.cost(),
            A_QUARTER_OF_AN_HOUR,
            "{case}: no sample"
        );
    }
}

// ---------- A frame the device rejects ----------

/// One frame of `primitives` into a [`DRIFT_VIEWPORT`] target of its own,
/// submitted and finalized as the surface does, with a command in its
/// encoder that the device rejects: a copy of two bytes, where a copy is a
/// multiple of four. One such command is enough for the device to run
/// nothing the encoder holds.
fn render_frame_the_device_rejects(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
    slices: &[BoundarySlice],
) {
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(fixture, width, height);
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui rejected frame test encoder"),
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
    let [from, to] = ["from", "to"].map(|label| {
        fixture.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: 8,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    });
    encoder.copy_buffer_to_buffer(&from, 0, &to, 0, 2);
    fixture.queue.submit(std::iter::once(encoder.finish()));
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    renderer.finalize_frame();
}

/// A device that finds one command of a frame's encoder invalid runs none of
/// them, and says so to its error handler, which logs and carries on. The
/// copies that fill the blocks of that frame's populations are among the
/// commands that never ran: the entries name blocks that hold what they held
/// before. The next frame must not replay them.
///
/// The blocks here held a blue square, whose entry is gone, and the rejected
/// frame populates a red one into them. Replayed, that entry draws the blue
/// square.
#[test]
fn a_population_of_a_frame_the_device_rejected_is_not_replayed() {
    let Some(fixture) = gpu() else { return };
    let red = one_rect_body(0.0, Color::RED);
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let want = reference(&fixture, &red);

    // The blue square is populated, and its entry goes with a frame that
    // does not draw it: its blocks are free, with its bytes still in them.
    let blue = one_rect_body(0.0, Color::BLUE);
    let gone = hit_slice(0..1);
    render_drift_frame(&fixture, &mut renderer, &blue, &[gone]);
    let blocks = renderer.boundary_geometry_cache[&gone.boundary_id].blocks;
    render_drift_frame(&fixture, &mut renderer, &[], &[]);
    assert_eq!(allocated(&renderer), [0; 5]);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);

    let slice = hit_slice(0..1);
    render_frame_the_device_rejects(&fixture, &mut renderer, &red, &[slice]);
    assert!(
        errors.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "the device rejected the frame"
    );
    assert_eq!(renderer.boundary_populations, 2);
    assert_eq!(
        renderer.boundary_geometry_cache[&slice.boundary_id].blocks, blocks,
        "the red square was populated into the blocks the blue one had"
    );

    for frame in ["the frame after", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &red, &[slice]);
        assert_same_frame(&got, &want, frame);
    }
    assert_eq!(
        renderer.boundary_populations, 3,
        "populated again by a frame the device ran"
    );
    assert_eq!(
        transient_and_retained_batches(&renderer),
        (0, 1),
        "and replayed by the one after it"
    );
}

// ---------- An entry dropped in the frame that replayed it ----------

/// A frame can replay an entry and then drop it: a first slice of the
/// boundary is a hit, and a second one, under a clip the entry does not
/// cover (PF-17), finds it stale and populates the boundary again. The
/// first slice's batches draw from the entry's blocks when the frame is
/// submitted, and the copies of that population run ahead of every draw of
/// the frame. So the population must not be given those blocks: they are
/// kept until the frame is submitted, and go back when the next one begins.
///
/// The wide body starts with the blue square. Given the dropped entry's
/// blocks, the population would put the blue square's vertices where the
/// red one's were, and the first slice would draw that under its own clip,
/// which is nothing. The squares are translucent, so that a red square
/// drawn by the second slice alone does not look like one drawn by both.
#[test]
fn an_entry_dropped_in_the_frame_that_replayed_it_keeps_its_blocks_until_the_next_frame() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let red = one_rect_body(0.0, Color::RED.with_alpha(128));
    let mut both = one_rect_body(100.0, Color::BLUE.with_alpha(128));
    both.extend(red.clone());
    let narrow = Primitive::Group(GroupPrimitive::with_primitives(red).clip(CLIP_OVER_RED));
    let wide = Primitive::Group(GroupPrimitive::with_primitives(both).clip(CLIP_OVER_BOTH));
    let first = hit_slice(0..1);
    let second = BoundarySlice {
        start: 1,
        end: 2,
        ..first
    };

    // The population under the narrow clip, and a replay of it.
    let narrow_frame = [narrow.clone()];
    let drawn_once = reference(&fixture, &narrow_frame);
    for frame in ["the population", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &narrow_frame, &[first]);
        assert_same_frame(&got, &drawn_once, frame);
    }
    let one_square = allocated(&renderer);
    assert!(one_square[0] > 0 && one_square[4] > 0);

    // A frame with both slices: the hit under the narrow clip replays the
    // entry, and the slice under the wide clip drops it and populates.
    let both_frame = [narrow, wide];
    let want = reference(&fixture, &both_frame);
    let spot = (CAPTURED_SPOT.1 * DRIFT_VIEWPORT.0 + CAPTURED_SPOT.0) as usize * 4;
    assert_ne!(
        want[spot..spot + 4],
        drawn_once[spot..spot + 4],
        "the red square drawn by both slices is not the one drawn by one"
    );
    let got = render_drift_frame(&fixture, &mut renderer, &both_frame, &[first, second]);
    assert_same_frame(&got, &want, "the frame that replays the entry and drops it");
    assert_eq!(
        transient_and_retained_batches(&renderer),
        (1, 1),
        "the first slice replayed the entry; the second was tessellated"
    );
    assert_eq!(renderer.boundary_populations, 2);
    assert_eq!(
        allocated(&renderer),
        one_square.map(|bytes| bytes * 3),
        "the two squares of the wide body, and the blocks the first slice drew from"
    );

    // The frame is submitted: those blocks go back, and both slices replay
    // the wide body.
    let got = render_drift_frame(&fixture, &mut renderer, &both_frame, &[first, second]);
    assert_same_frame(&got, &want, "the frame after");
    assert_eq!(transient_and_retained_batches(&renderer), (0, 2));
    assert_eq!(renderer.boundary_populations, 2);
    assert_eq!(
        allocated(&renderer),
        one_square.map(|bytes| bytes * 2),
        "the wide body alone"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// The blocks a frame keeps for its batches are named by no entry, and an
/// exhaustion later in that frame returns every block of the buffers at
/// once, those included. They must not be returned a second time when the
/// next frame begins: by then they may be another entry's.
///
/// The frame is the one above, with the buffers full when the slice under
/// the wide clip comes to populate.
#[test]
fn blocks_kept_for_a_frame_that_then_exhausts_the_buffers_go_back_once() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let red = one_rect_body(0.0, Color::RED.with_alpha(128));
    let mut both = one_rect_body(100.0, Color::BLUE.with_alpha(128));
    both.extend(red.clone());
    let narrow = Primitive::Group(GroupPrimitive::with_primitives(red).clip(CLIP_OVER_RED));
    let wide = Primitive::Group(GroupPrimitive::with_primitives(both).clip(CLIP_OVER_BOTH));
    let first = hit_slice(0..1);
    let second = BoundarySlice {
        start: 1,
        end: 2,
        ..first
    };
    let narrow_frame = [narrow.clone()];
    render_drift_frame(&fixture, &mut renderer, &narrow_frame, &[first]);
    let one_square = allocated(&renderer);
    assert!(one_square[0] > 0 && one_square[4] > 0);

    let both_frame = [narrow, wide];
    let want = reference(&fixture, &both_frame);
    renderer.boundary_buffers.fill_for_test();
    let got = render_drift_frame(&fixture, &mut renderer, &both_frame, &[first, second]);
    assert_same_frame(&got, &want, "the exhausted frame");
    assert_eq!(
        transient_and_retained_batches(&renderer),
        (1, 1),
        "the first slice replayed the entry before the second found no room"
    );
    assert!(renderer.boundary_geometry_cache.is_empty());
    assert_eq!(allocated(&renderer), [0; 5]);

    // The next frame populates under the narrow clip, and again under the
    // wide one: what is allocated is the wide body's two squares.
    for frame in ["the frame after", "its replay"] {
        let got = render_drift_frame(&fixture, &mut renderer, &both_frame, &[first, second]);
        assert_same_frame(&got, &want, frame);
        assert_eq!(
            allocated(&renderer),
            one_square.map(|bytes| bytes * 2),
            "{frame}"
        );
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// Room for the one rect of [`one_rect_body`] in a boundary buffer (144
/// bytes of vertices), not for two.
const ROOM_FOR_ONE_RECT: usize = 256;

/// A boundary can be captured again in every frame that draws it and still
/// arrive as a hit: of a capture this renderer has not seen, because the
/// frames between were displaced or skipped (PF-1). It populates again each
/// time. The entry it drops was last used by a frame that is submitted, so
/// its blocks go back at once and the population is given them again. Kept
/// until the next frame, as the blocks of an entry this frame replayed are,
/// they would cost every such boundary a second copy of itself in the
/// boundary buffers.
#[test]
fn a_boundary_captured_again_every_frame_is_populated_into_the_blocks_it_had() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    renderer.boundary_buffers = boundary_buffers::BoundaryBufferSet::with_initial_capacity(
        &fixture.device,
        ROOM_FOR_ONE_RECT,
    );
    let body = one_rect_body(0.0, Color::RED);
    let mut slice = hit_slice(0..1);
    let want = reference(&fixture, &body);

    let mut blocks = None;
    for frame in 0..6 {
        slice.capture_id = BoundaryCaptureId::next();
        let got = render_drift_frame(&fixture, &mut renderer, &body, &[slice]);
        assert_same_frame(&got, &want, &format!("frame {frame}"));
        let held = renderer.boundary_geometry_cache[&slice.boundary_id].blocks;
        assert_eq!(
            *blocks.get_or_insert(held),
            held,
            "frame {frame}: the blocks of the entry before it"
        );
        assert_eq!(allocated(&renderer), [144, 0, 0, 0, 24], "frame {frame}");
    }
    assert_eq!(renderer.boundary_populations, 6);
    assert_eq!(
        renderer.boundary_buffers.unified.capacity_bytes, ROOM_FOR_ONE_RECT,
        "the buffer never held two copies of the boundary"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// The same boundary in a renderer whose frames are never finalized (the
/// pixel harness of kui-test renders that way). Nothing there tells the
/// frame that last used an entry from the one being built, so the blocks of
/// every entry dropped while a frame is tessellated are kept for that
/// frame. They go back when the next one begins: the boundary holds two
/// copies of itself while it is populated, and never a third.
#[test]
fn a_boundary_captured_again_every_frame_holds_two_copies_at_most_without_finalize() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let body = one_rect_body(0.0, Color::RED);
    let mut slice = hit_slice(0..1);
    let want = reference(&fixture, &body);

    for frame in 0..6 {
        slice.capture_id = BoundaryCaptureId::next();
        let got = render_frame_without_finalize(&fixture, &mut renderer, &body, &[slice]);
        assert_same_frame(&got, &want, &format!("frame {frame}"));
        let copies = if frame == 0 { 1 } else { 2 };
        assert_eq!(
            allocated(&renderer),
            [144 * copies, 0, 0, 0, 24 * copies],
            "frame {frame}"
        );
    }
    assert_eq!(renderer.boundary_populations, 6);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

// ---------- The copies come before the raster capture passes ----------

/// A raster capture pass draws from the boundary buffers, and the capture
/// passes are the first thing a frame's main passes run. The frame's copies
/// are recorded ahead of them, so that what a capture pass draws from a
/// block the frame populated is that population's bytes, not what the block
/// held before.
///
/// `render` queues no job that draws from such a block today. A job is
/// queued by a hit that replays its entry, an entry is not replayed in the
/// frame that populated it, and a population takes the job its boundary had
/// queued with it. So the job is queued here by hand: it stands under a
/// boundary the frame only replays, and it draws the segment of a boundary
/// that is gone, from the blocks the frame's population is given. The test
/// pins the order the copies are recorded in.
///
/// Those blocks held a blue square, and the population puts a red one of
/// the same shape there. The snapshot the job made is composited in the
/// next frame, which draws the green square's boundary alone. A snapshot is
/// composited from its own first pixel, moved as far as its boundary has
/// moved since, and the green square's has not moved: so the composite
/// stands where the red square was populated, and shows which of the two
/// the capture pass drew.
#[test]
fn a_raster_capture_pass_draws_what_the_frame_s_copies_put_in_the_blocks() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let blue = one_rect_body(0.0, Color::BLUE);
    let gone = hit_slice(0..1);
    let green = one_rect_body(100.0, Color::GREEN);
    let replayed = hit_slice(0..1);

    // The blue square is populated. The next frame draws the green one
    // and not the blue: the blue square's entry goes when that frame ends,
    // and its blocks are free with its bytes still in them.
    render_drift_frame(&fixture, &mut renderer, &blue, &[gone]);
    let entry = &renderer.boundary_geometry_cache[&gone.boundary_id];
    let blocks = entry.blocks;
    let job = boundary_raster_cache::RasterCaptureJob {
        boundary_id: replayed.boundary_id,
        capture_id: replayed.capture_id,
        segments: entry.segments.clone(),
        capture_bounds: entry.paint_bounds.expect("a rect has paint bounds"),
        scale_factor: 1.0,
    };
    render_drift_frame(&fixture, &mut renderer, &green, &[replayed]);
    assert!(
        !renderer
            .boundary_geometry_cache
            .contains_key(&gone.boundary_id),
        "the blue square's entry went with the frame that did not draw it"
    );
    assert_eq!(
        allocated(&renderer),
        [144, 0, 0, 0, 24],
        "the green square's blocks alone"
    );

    // The frame the job waits for replays the green square and populates
    // a red one where the blue one was.
    renderer.scratch_boundary_raster_capture_jobs.push(job);
    let mut primitives = green;
    primitives.extend(one_rect_body(0.0, Color::RED));
    let populated = hit_slice(1..2);
    let slices = [replayed, populated];
    let rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &slices);
    assert_eq!(body_spots(&rgba), (Paint::Red, Paint::Neither));
    assert_eq!(
        renderer.boundary_geometry_cache[&populated.boundary_id].blocks, blocks,
        "the red square was populated into the blocks the job draws from"
    );
    assert!(
        renderer
            .boundary_raster_cache
            .contains(replayed.boundary_id),
        "the capture pass ran the job"
    );

    // The green square's boundary is composited from that snapshot, and
    // nothing else is drawn.
    let rgba = render_drift_frame(&fixture, &mut renderer, &primitives[..1], &[replayed]);
    assert!(
        renderer
            .scratch_batches
            .iter()
            .any(|batch| matches!(batch, DrawBatch::RasterCacheComposite { .. })),
        "the green square's boundary is composited"
    );
    assert_eq!(
        body_spots(&rgba),
        (Paint::Red, Paint::Neither),
        "the capture pass drew the red square the frame's copies had put in the blocks"
    );
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}
