//! What a boundary population costs, measured on a headless device. Every
//! test here is ignored: they print timings and assert nothing about them.
//! Run them by hand on an optimized build, one at a time, each by its own
//! name:
//!
//! ```text
//! cargo test --offline --locked -p kui --lib --features testing,metrics \
//!     --profile bench population_measure::cold_start_measure -- --ignored --nocapture
//! ```
//!
//! The seed of the population gate's estimate is derived from what
//! `frames_measure` and `surrounded_measure` print as "gate sample" and
//! from `cold_start_measure` ([`population_gate::PopulationGate::SEED`]).
#![allow(clippy::too_many_lines)]

use std::time::{Duration, Instant};

use super::*;
use crate::interaction::ElementId;
use crate::layout::Transform2D;
use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;
use crate::render::{BoundaryCaptureId, BoundarySlice};

/// The bodies measured, and how many primitives of each.
const BODIES: [(&str, &[usize]); 3] = [
    ("rects", &[1, 64, 1_000, 4_000]),
    ("text", &[1, 1_000, 4_000]),
    ("chart", &[16, 64, 256, 1_000, 3_840]),
];

/// The first `n` primitives of a body of `kind`: `rects` and `text` on a
/// grid inside a 1200 x 800 viewport, where nothing overlaps, so no path
/// can cull what another one draws, and `chart` the heavy chart scene.
fn body_of(kind: &str, n: usize) -> Vec<Primitive> {
    use crate::layout::{Point, Rect};
    use crate::render::primitives::TextPrimitive;
    use crate::style::Color;

    if kind == "chart" {
        return heavy_chart_scene_body(n);
    }
    (0..n)
        .map(|i| {
            let col = (i % 100) as f32;
            let row = (i / 100) as f32;
            match kind {
                "rects" => Primitive::filled_rect(
                    Rect::from_xywh(col * 12.0, row * 20.0, 8.0, 12.0),
                    Color::RED,
                ),
                "text" => {
                    let mut text = TextPrimitive::new(
                        format!("{:.2}", 100.0 + (i % 400) as f32 * 0.25),
                        Point::new((i % 20) as f32 * 60.0, (i / 20 % 50) as f32 * 16.0),
                    );
                    std::sync::Arc::make_mut(&mut text.style).color = Color::BLACK;
                    Primitive::Text(text)
                }
                other => panic!("unknown body kind {other}"),
            }
        })
        .collect()
}

fn micros(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e6
}

fn summary(samples: &mut [Duration]) -> String {
    samples.sort();
    let pick = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    format!(
        "min {:>9.1}  p50 {:>9.1}  p90 {:>9.1}  max {:>9.1}",
        micros(samples[0]),
        micros(pick(0.5)),
        micros(pick(0.9)),
        micros(samples[samples.len() - 1]),
    )
}

fn fixture() -> test_gpu_fixture::TestGpuFixture {
    test_gpu_fixture::TestGpuFixture::try_new()
        .expect("population measurements require a headless GPU adapter")
}

/// What one frame took: the `render` call on the render thread, and the
/// wall time from its submission until the GPU had finished it.
struct FrameTimes {
    render: Duration,
    submitted: Duration,
}

/// Render `primitives` as one [`CHART_VIEWPORT`] frame, submit it, wait for
/// the GPU and finalize.
fn time_frame(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    target: &(wgpu::Texture, wgpu::TextureView),
    primitives: &[Primitive],
    slices: &[BoundarySlice],
) -> FrameTimes {
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("population measurement"),
        });
    let started = Instant::now();
    renderer.render(
        &mut encoder,
        &target.1,
        &target.0,
        primitives,
        CHART_VIEWPORT,
        1.0,
        None,
        slices,
    );
    let render = started.elapsed();
    let commands = encoder.finish();
    let started = Instant::now();
    fixture.queue.submit(std::iter::once(commands));
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    let submitted = started.elapsed();
    renderer.finalize_frame();
    FrameTimes { render, submitted }
}

/// How many of the last frame's batches composite a raster snapshot, and how
/// many draw from the boundary buffers.
fn composited_and_replayed(renderer: &UnifiedRenderer) -> (usize, usize) {
    let count = |wanted: fn(&DrawBatch) -> bool| {
        renderer
            .scratch_batches
            .iter()
            .filter(|batch| wanted(batch))
            .count()
    };
    (
        count(|batch| matches!(batch, DrawBatch::RasterCacheComposite { .. })),
        count(|batch| matches!(batch, DrawBatch::BoundaryGeometry { .. })),
    )
}

fn print_profile() {
    println!(
        "profile: {}",
        if cfg!(debug_assertions) {
            "dev (opt-level 1, debug assertions)"
        } else {
            "optimized (no debug assertions)"
        }
    );
}

/// Whole frames with a boundary of each body in them: drawn with no slice,
/// drawn uncached (its population deferred), populated, and replayed from
/// its retained geometry on the first hit; once promoted, composited from
/// its raster snapshot in one draw, and replayed from its geometry again
/// while it stands half a pixel off the grid, where no snapshot is
/// composited. Also the call that tessellates and populates alone; what the
/// gate was told each population took; and what the GPU took over a frame
/// that populates against one that does not.
#[test]
#[ignore = "population measurement: run by hand"]
fn frames_measure() {
    const WARMUP: usize = 5;
    const SAMPLES: usize = 25;

    let fixture = fixture();
    print_profile();
    println!("all times in microseconds; {SAMPLES} samples after {WARMUP} warm-up runs");
    let target = scissor_test_target(&fixture, 1200, 800);
    let viewport = CHART_VIEWPORT;

    for (kind, sizes) in BODIES {
        println!();
        println!("== body: {kind} ==");
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        for &n in sizes {
            let primitives = body_of(kind, n);
            let slice_of = |id: ElementId| BoundarySlice {
                boundary_id: id,
                capture_id: BoundaryCaptureId::next(),
                start: 0,
                end: n,
                cache_hit: true,
                replay_delta: None,
            };

            // Warm the atlas, the shaping cache and the scratch buffers.
            renderer.set_population_budget(Duration::MAX);
            for _ in 0..3 {
                time_frame(&fixture, &mut renderer, &target, &primitives, &[]);
            }

            // (a) The call that tessellates the slice and populates it.
            let cache_version =
                boundary_cache::CacheVersion::new(viewport, 1.0, renderer.atlas.generation());
            let white_uv = renderer.atlas.white_uv();
            let mut vertices = Vec::new();
            let mut rounded = Vec::new();
            let mut lines = Vec::new();
            let mut paths = Vec::new();
            let mut indices = Vec::new();
            let mut batches = Vec::new();
            let mut population = Vec::with_capacity(SAMPLES);
            let mut segment_count = 0;
            let id = ElementId::next_unique();
            for sample in 0..WARMUP + SAMPLES {
                vertices.clear();
                rounded.clear();
                lines.clear();
                paths.clear();
                indices.clear();
                batches.clear();
                let slice = slice_of(id);
                let started = Instant::now();
                let handled = renderer.try_handle_boundary_slice(
                    &slice,
                    &primitives,
                    white_uv,
                    1.0,
                    UnifiedVertex::NO_CLIP,
                    viewport,
                    &mut vertices,
                    &mut rounded,
                    &mut lines,
                    &mut paths,
                    &mut indices,
                    &mut batches,
                    cache_version,
                );
                let took = started.elapsed();
                assert!(handled, "{kind} n={n}: the population ran");
                segment_count = renderer.boundary_geometry_cache[&id].segments.len();
                renderer.drop_boundary_entry(id);
                if sample >= WARMUP {
                    population.push(took);
                }
            }
            let vertex_count = vertices.len() + rounded.len() + lines.len() + paths.len();

            // (b) Whole frames.
            let mut plain = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let took = time_frame(&fixture, &mut renderer, &target, &primitives, &[]);
                if sample >= WARMUP {
                    plain.push(took.render);
                }
            }
            renderer.set_population_budget(Duration::ZERO);
            let deferred_slice = slice_of(ElementId::next_unique());
            let mut uncached = Vec::with_capacity(SAMPLES);
            let mut uncached_submitted = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let took = time_frame(
                    &fixture,
                    &mut renderer,
                    &target,
                    &primitives,
                    std::slice::from_ref(&deferred_slice),
                );
                assert!(
                    !renderer
                        .boundary_geometry_cache
                        .contains_key(&deferred_slice.boundary_id)
                );
                if sample >= WARMUP {
                    uncached.push(took.render);
                    uncached_submitted.push(took.submitted);
                }
            }
            let mut populating = Vec::with_capacity(SAMPLES);
            let mut populating_submitted = Vec::with_capacity(SAMPLES);
            let mut gate_sample = Vec::with_capacity(SAMPLES);
            let mut first_hit = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let slice = slice_of(ElementId::next_unique());
                // The frame before a population drew the slice uncached:
                // the frame's own buffers hold it already.
                renderer.set_population_budget(Duration::ZERO);
                time_frame(
                    &fixture,
                    &mut renderer,
                    &target,
                    &primitives,
                    std::slice::from_ref(&slice),
                );
                renderer.set_population_budget(Duration::MAX);
                let took = time_frame(
                    &fixture,
                    &mut renderer,
                    &target,
                    &primitives,
                    std::slice::from_ref(&slice),
                );
                assert!(
                    renderer
                        .boundary_geometry_cache
                        .contains_key(&slice.boundary_id)
                );
                let (_, sampled) = renderer
                    .population_gate
                    .last_sample()
                    .expect("the frame populated");
                if sample >= WARMUP {
                    populating.push(took.render);
                    populating_submitted.push(took.submitted);
                    gate_sample.push(sampled);
                }
                let took = time_frame(
                    &fixture,
                    &mut renderer,
                    &target,
                    &primitives,
                    std::slice::from_ref(&slice),
                );
                if sample >= WARMUP {
                    first_hit.push(took.render);
                }
            }
            // A boundary hit frame after frame: populated, its first hits
            // replay the retained geometry, and the one that reaches the
            // promotion threshold captures a raster snapshot. Every hit
            // after that composites it, until the boundary stands between
            // pixels.
            let promoted_slice = slice_of(ElementId::next_unique());
            for _ in 0..=PROMOTION_THRESHOLD {
                time_frame(
                    &fixture,
                    &mut renderer,
                    &target,
                    &primitives,
                    std::slice::from_ref(&promoted_slice),
                );
            }
            let between_pixels = BoundarySlice {
                replay_delta: Some(Transform2D::translate(0.5, 0.0)),
                ..promoted_slice
            };
            let mut composited = Vec::with_capacity(SAMPLES);
            let mut half_a_pixel_off = Vec::with_capacity(SAMPLES);
            for (slice, composites, samples) in [
                (promoted_slice, true, &mut composited),
                (between_pixels, false, &mut half_a_pixel_off),
            ] {
                for sample in 0..WARMUP + SAMPLES {
                    let took = time_frame(
                        &fixture,
                        &mut renderer,
                        &target,
                        &primitives,
                        std::slice::from_ref(&slice),
                    );
                    let (snapshots, segments) = composited_and_replayed(&renderer);
                    assert_eq!(
                        (snapshots, segments > 0),
                        if composites { (1, false) } else { (0, true) },
                        "{kind} n={n}: {snapshots} batches composite a snapshot and \
                         {segments} replay geometry"
                    );
                    if sample >= WARMUP {
                        samples.push(took.render);
                    }
                }
            }

            println!("n = {n:>5} ({vertex_count} vertices, {segment_count} retained segments)");
            println!("  population alone      {}", summary(&mut population));
            println!("  frame, no slice       {}", summary(&mut plain));
            println!("  frame, uncached slice {}", summary(&mut uncached));
            println!("  frame, populating     {}", summary(&mut populating));
            println!("  frame, first hit      {}", summary(&mut first_hit));
            println!("  frame, composited     {}", summary(&mut composited));
            println!("  frame, half a px off  {}", summary(&mut half_a_pixel_off));
            println!("  gate sample           {}", summary(&mut gate_sample));
            println!(
                "  gpu done, uncached    {}",
                summary(&mut uncached_submitted)
            );
            println!(
                "  gpu done, populating  {}",
                summary(&mut populating_submitted)
            );
        }
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

/// Two parts of what the gate learns from, each alone: taking a
/// population's blocks and listing its segments, and recording the copies
/// that fill the blocks. The third, the split of a batch the slice's first
/// primitives coalesced into, shows in the last row of
/// `surrounded_measure`.
#[test]
#[ignore = "population measurement: run by hand"]
fn preparation_measure() {
    let fixture = fixture();
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (texture, view) = scissor_test_target(&fixture, 1200, 800);
    println!(
        "optimized={}, microseconds; 25 samples after 5 warm-up runs",
        !cfg!(debug_assertions)
    );
    for (kind, sizes) in BODIES {
        for &n in sizes {
            let body = body_of(kind, n);
            let slice = hit_slice_over(&body);
            // A frame that draws the slice uncached: the frame's own
            // buffers hold its bytes from offset zero.
            renderer.set_population_budget(Duration::ZERO);
            render_scissor_test_frame(
                &fixture,
                &mut renderer,
                &texture,
                &view,
                &body,
                std::slice::from_ref(&slice),
                CHART_VIEWPORT,
            );
            let (mut vertices, mut rounded, mut lines, mut paths, mut indices, mut batches) = (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
            let white_uv = renderer.atlas.white_uv();
            let cache_version =
                boundary_cache::CacheVersion::new(CHART_VIEWPORT, 1.0, renderer.atlas.generation());
            assert!(renderer.try_handle_boundary_slice(
                &slice,
                &body,
                white_uv,
                1.0,
                UnifiedVertex::NO_CLIP,
                CHART_VIEWPORT,
                &mut vertices,
                &mut rounded,
                &mut lines,
                &mut paths,
                &mut indices,
                &mut batches,
                cache_version
            ));
            let pre = boundary_cache::SnapshotState {
                batch_len: 0,
                index_len: 0,
                vertex_counts: [0; 4],
            };
            let mut prepared = Vec::new();
            let mut recorded = Vec::new();
            let mut count = 0;
            for sample in 0..30 {
                let started = Instant::now();
                let (allocation, segments) = renderer
                    .snapshot_boundary_to_gpu(
                        &pre, &vertices, &rounded, &lines, &paths, &indices, &batches,
                    )
                    .expect("the blocks fit");
                let preparation = started.elapsed();
                count = segments.len();
                // The entry that waits for the copy: none is recorded
                // without one.
                let mut entry = boundary_cache::BoundaryGeometryCache::new(
                    cache_version,
                    renderer.frame_counter,
                );
                entry.blocks = allocation.blocks;
                entry.copies_pending = true;
                renderer
                    .boundary_geometry_cache
                    .insert(slice.boundary_id, entry);
                renderer
                    .scratch_population_copies
                    .push(boundary_buffers::PopulationCopy {
                        boundary_id: slice.boundary_id,
                        blocks: allocation.blocks,
                        vertex_source: pre.vertex_byte_offsets(),
                        index_source: 0,
                        sample: None,
                    });
                let mut encoder = fixture
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                let started = Instant::now();
                renderer.encode_population_copies(&mut encoder);
                let recording = started.elapsed();
                fixture.queue.submit(std::iter::once(encoder.finish()));
                let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
                renderer.boundary_geometry_cache.remove(&slice.boundary_id);
                renderer.boundary_buffers.free_blocks(&allocation.blocks);
                renderer.boundary_segment_lists.give(segments);
                if sample >= 5 {
                    prepared.push(preparation);
                    recorded.push(recording);
                }
            }
            let bytes = vertices.len() * 36
                + rounded.len() * 100
                + lines.len() * 44
                + paths.len() * 32
                + indices.len() * 4;
            println!("{kind} n={n} segments={count} bytes={bytes}");
            println!("  blocks and segments   {}", summary(&mut prepared));
            println!("  recording the copies  {}", summary(&mut recorded));
        }
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A populating frame and the first hit after it, with 200 kB of unrelated
/// content before the slice and 200 kB after it in the frame's own buffers,
/// and what the gate was told the population took.
///
/// The last body stands behind a boundary of one primitive, a copy of its
/// own first one, which is populated in the same frame. The body's first
/// primitives coalesce into that boundary's batch, so its population splits
/// the batch: one batch is inserted ahead of the slice's other 3,167.
#[test]
#[ignore = "population measurement: run by hand"]
fn surrounded_measure() {
    use crate::layout::Rect;
    use crate::style::Color;

    let fixture = fixture();
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = scissor_test_target(&fixture, 1200, 800);
    for (kind, n, splits) in [
        ("rects", 1, false),
        ("chart", 3_840, false),
        ("chart", 3_840, true),
    ] {
        let context = |after: bool| {
            (0..1_191)
                .map(|i| {
                    Primitive::filled_rect(
                        Rect::from_xywh(
                            (i % 100) as f32 * 12.0 + f32::from(after),
                            (i / 100) as f32 * 20.0 + 500.0,
                            2.0,
                            2.0,
                        ),
                        Color::rgba(100, 100, 100, 100),
                    )
                })
                .collect::<Vec<_>>()
        };
        let body = body_of(kind, n);
        let mut primitives = context(false);
        if splits {
            primitives.push(body[0].clone());
        }
        let start = primitives.len();
        primitives.extend(body);
        primitives.extend(context(true));
        let mut populate = Vec::new();
        let mut first_hit = Vec::new();
        let mut gate_sample = Vec::new();
        for sample in 0..30 {
            let slice_of = |start: usize, end: usize| BoundarySlice {
                boundary_id: ElementId::next_unique(),
                capture_id: BoundaryCaptureId::next(),
                start,
                end,
                cache_hit: true,
                replay_delta: None,
            };
            let mut slices = Vec::new();
            if splits {
                slices.push(slice_of(start - 1, start));
            }
            let subject = slice_of(start, start + n);
            slices.push(subject);
            let slice = slices.as_slice();
            renderer.set_population_budget(Duration::ZERO);
            time_frame(&fixture, &mut renderer, &target, &primitives, slice);
            let uncached_batches = renderer.scratch_batches.len();
            renderer.set_population_budget(Duration::MAX);
            let populating = time_frame(&fixture, &mut renderer, &target, &primitives, slice);
            assert!(
                renderer
                    .boundary_geometry_cache
                    .contains_key(&subject.boundary_id)
            );
            assert_eq!(
                renderer.scratch_batches.len(),
                uncached_batches + usize::from(splits),
                "{kind} n={n}: the population splits a batch only behind the other boundary"
            );
            let (upload, sampled) = renderer
                .population_gate
                .last_sample()
                .expect("the frame populated");
            assert_eq!(
                upload.segments,
                renderer.boundary_geometry_cache[&subject.boundary_id]
                    .segments
                    .len(),
                "{kind} n={n}: the sample is the subject's, the frame's last population"
            );
            let hit = time_frame(&fixture, &mut renderer, &target, &primitives, slice);
            if sample >= 5 {
                populate.push(populating.render);
                first_hit.push(hit.render);
                gate_sample.push(sampled);
            }
        }
        println!(
            "surrounded {kind} n={n}{}: 200088 bytes (1191 translucent rects) before and after; \
             microseconds",
            if splits {
                ", behind a boundary of its own first primitive"
            } else {
                ""
            }
        );
        println!("  frame, populating {}", summary(&mut populate));
        println!("  frame, first hit  {}", summary(&mut first_hit));
        println!("  gate sample       {}", summary(&mut gate_sample));
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// What the gate is told each of a renderer's first populations took, in
/// the order they ran: a device and a renderer of its own for each body,
/// and one frame that draws the body with no slice before the first
/// population, as the frame before a boundary's first cache hit does.
///
/// What it prints first are the first populations of a process only where
/// no other test ran in that process before it: name this test alone.
#[test]
#[ignore = "population measurement: run by hand"]
fn cold_start_measure() {
    const POPULATIONS: usize = 60;

    print_profile();
    for (kind, n) in [("rects", 1), ("chart", 3_840)] {
        let fixture = fixture();
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        let target = scissor_test_target(&fixture, 1200, 800);
        renderer.set_population_budget(Duration::MAX);
        let primitives = body_of(kind, n);
        time_frame(&fixture, &mut renderer, &target, &primitives, &[]);
        let mut samples = Vec::with_capacity(POPULATIONS);
        for _ in 0..POPULATIONS {
            // A boundary of its own each frame: the one before it is
            // dropped when this frame is finalized.
            let slice = hit_slice_over(&primitives);
            time_frame(
                &fixture,
                &mut renderer,
                &target,
                &primitives,
                std::slice::from_ref(&slice),
            );
            let (_, took) = renderer
                .population_gate
                .last_sample()
                .expect("the frame populated");
            samples.push(took);
        }
        println!(
            "cold start, {kind} n={n}: the gate's sample of each of a renderer's first \
             {POPULATIONS} populations, microseconds"
        );
        for decade in samples.chunks(10) {
            let row: Vec<String> = decade
                .iter()
                .map(|&took| format!("{:>7.1}", micros(took)))
                .collect();
            println!("  {}", row.join(" "));
        }
        println!("  populations  1 to 30  {}", summary(&mut samples[..30]));
        println!("  populations 31 to 60  {}", summary(&mut samples[30..]));
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

/// What the GPU takes over the copies of one population, on a device of
/// its own, with no frame around them.
///
/// Two readings of the same commands, each against a control that copies
/// four bytes, so that both hold a command buffer the GPU has to run:
///
/// - the GPU's own clock, from the end of a one-pixel render pass before
///   the copies to the start of one after them. Apple GPUs sample their
///   counters at pass boundaries only, so the copies cannot be timestamped
///   themselves. The queries are resolved once the GPU has finished the
///   commands: resolved in the same command buffer, Metal reads a stale end
///   value (`gpu_pass_timer.rs`);
/// - the wall time from the submission of a command buffer that holds
///   nothing but the copies until the GPU has finished it.
#[test]
#[ignore = "population measurement: run by hand"]
fn gpu_copy_measure() {
    const WARMUP: usize = 10;
    const SAMPLES: usize = 40;

    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL | wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(
        instance.enumerate_adapters(wgpu::Backends::METAL | wgpu::Backends::VULKAN),
    )
    .into_iter()
    .find(|adapter| adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY))
    .expect("a headless adapter with timestamp queries");
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("population copy timing"),
        required_features: wgpu::Features::TIMESTAMP_QUERY,
        required_limits: adapter.limits(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .expect("a device with timestamp queries");
    let period = f64::from(queue.get_timestamp_period());
    println!(
        "{} ({:?}); timestamp period {period} ns; microseconds; {SAMPLES} samples after \
         {WARMUP} warm-up runs, copies and control alternating",
        info.name, info.backend
    );

    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("population copy timestamps"),
        ty: wgpu::QueryType::Timestamp,
        count: 4,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("population copy timestamp resolve"),
        size: 32,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("population copy timestamp readback"),
        size: 32,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let pixel = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("population copy bracket"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default());
    // A pass that draws nothing, with the GPU's clock read as it begins
    // (into query `first`) and as it ends (into the query after it).
    let bracket = |encoder: &mut wgpu::CommandEncoder, first: u32| {
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("population copy bracket"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &pixel,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                query_set: &queries,
                beginning_of_pass_write_index: Some(first),
                end_of_pass_write_index: Some(first + 1),
            }),
            occlusion_query_set: None,
            multiview_mask: None,
        }));
    };
    let wait = || {
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the GPU finishes the commands");
    };
    let buffers = |sizes: &[u64]| -> Vec<wgpu::Buffer> {
        sizes
            .iter()
            .map(|&size| {
                // As the frame's own buffers and the boundary buffers are.
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("population copy measurement"),
                    size,
                    usage: wgpu::BufferUsages::VERTEX
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&buffer, 0, &vec![1_u8; size as usize]);
                buffer
            })
            .collect()
    };

    // The blocks of a population, in bytes: vertices by pipeline, then the
    // indices. The first is the control.
    let populations: [(&str, &[u64]); 5] = [
        ("control", &[4]),
        ("one rect, 168 B", &[144, 24]),
        ("4,000 rects, 672 kB", &[576_000, 96_000]),
        (
            "the heavy chart scene, 3.6 MB",
            &[221_184, 2_221_824, 589_824, 610_560],
        ),
        (
            "five heavy chart scenes, 18 MB",
            &[1_105_920, 11_109_120, 2_949_120, 3_052_800],
        ),
    ];
    let copies: Vec<(Vec<wgpu::Buffer>, Vec<wgpu::Buffer>)> = populations
        .iter()
        .map(|(_, sizes)| (buffers(sizes), buffers(sizes)))
        .collect();
    queue.submit(std::iter::empty());
    wait();
    let record_copies = |encoder: &mut wgpu::CommandEncoder, population: usize| {
        let (sources, destinations) = &copies[population];
        for ((source, destination), &size) in sources
            .iter()
            .zip(destinations)
            .zip(populations[population].1)
        {
            encoder.copy_buffer_to_buffer(source, 0, destination, 0, size);
        }
    };

    let mut stamped = vec![Vec::new(); populations.len()];
    let mut submitted = vec![Vec::new(); populations.len()];
    for sample in 0..WARMUP + SAMPLES {
        for population in 0..populations.len() {
            // The GPU's clock around the copies.
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            bracket(&mut encoder, 0);
            record_copies(&mut encoder, population);
            bracket(&mut encoder, 2);
            queue.submit(std::iter::once(encoder.finish()));
            wait();
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.resolve_query_set(&queries, 0..4, &resolve, 0);
            encoder.copy_buffer_to_buffer(&resolve, 0, &readback, 0, 32);
            queue.submit(std::iter::once(encoder.finish()));
            let (sender, receiver) = std::sync::mpsc::channel();
            readback.map_async(wgpu::MapMode::Read, .., move |result| {
                sender.send(result).expect("the test waits for the map");
            });
            wait();
            receiver
                .recv()
                .expect("the map callback ran")
                .expect("the timestamps are mapped");
            let stamps: [u64; 4] = {
                let mapped = readback
                    .get_mapped_range(..)
                    .expect("the timestamps are readable");
                bytemuck::pod_read_unaligned(&mapped[..])
            };
            readback.unmap();
            // A clock that did not run, or ran backwards, is no reading.
            let between = (stamps[1] > 0 && stamps[2] >= stamps[1])
                .then(|| Duration::from_secs_f64((stamps[2] - stamps[1]) as f64 * period * 1e-9));

            // The wall clock around a command buffer of the copies.
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            record_copies(&mut encoder, population);
            let commands = encoder.finish();
            let started = Instant::now();
            queue.submit(std::iter::once(commands));
            wait();
            let done = started.elapsed();

            if sample >= WARMUP {
                stamped[population].extend(between);
                submitted[population].push(done);
            }
        }
    }
    for (population, (what, sizes)) in populations.iter().enumerate() {
        let bytes: u64 = sizes.iter().sum();
        println!("{what}: {} copies, {bytes} bytes", sizes.len());
        let readings = stamped[population].len();
        if readings == 0 {
            println!(
                "  gpu clock              no reading: the clock did not run between the passes"
            );
        } else {
            println!(
                "  gpu clock              {}  ({readings} readings)",
                summary(&mut stamped[population])
            );
        }
        println!(
            "  submit to done         {}",
            summary(&mut submitted[population])
        );
    }
}
