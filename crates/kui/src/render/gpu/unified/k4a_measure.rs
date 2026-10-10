//! Ignored measurement harness retained for reproducible K4a before/after runs.
#![allow(clippy::too_many_lines)]

use super::*;

// ---------- PF-12 measurement (scratch; not committed) ----------

fn k4a_pf12_body(kind: &str, n: usize) -> Vec<Primitive> {
    use crate::layout::{Point, Rect};
    use crate::render::primitives::TextPrimitive;
    use crate::style::Color;
    // A 100-column grid inside a 1200 x 800 viewport: nothing overlaps, so
    // no path can cull what another one draws.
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

/// The `chart_grid_stress` draw routine of kui-perf-harness (the content of
/// its `animated_boundary_heavy` scene), as the primitives it records: 96
/// charts of 7 dashed gridlines, 16 wicks, 16 candle bodies and one
/// 16-point path. 3,840 primitives; `n` takes the first `n`.
fn k4a_pf12_chart_body(n: usize) -> Vec<Primitive> {
    use crate::layout::{Point, Rect};
    use crate::render::primitives::{LinePrimitive, PathCommand, PathPrimitive};
    use crate::style::{Color, DashPattern, Stroke};
    let (cols, rows) = (12, 8);
    let (cell_w, cell_h) = (1200.0 / cols as f32, 800.0 / rows as f32);
    let mut out = Vec::with_capacity(3_840);
    for row in 0..rows {
        for col in 0..cols {
            let (x, y) = (col as f32 * cell_w, row as f32 * cell_h);
            let phase = (row * cols + col) as f32 * 0.05;
            let pad = 6.0;
            let (ix, iy) = (x + pad, y + pad);
            let (iw, ih) = (cell_w - 2.0 * pad, cell_h - 2.0 * pad);
            let grid = Stroke::new(Color::rgba(255, 255, 255, 24), 1.0);
            for i in 1..8 {
                let gy = iy + ih * (i as f32 / 8.0);
                out.push(Primitive::Line(LinePrimitive::dashed(
                    Point::new(ix, gy),
                    Point::new(ix + iw, gy),
                    grid,
                    DashPattern::new(4.0, 4.0),
                )));
            }
            let wick = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
            let outer = iw / 16.0;
            let body_w = outer * 0.6;
            let mut points = Vec::with_capacity(16);
            for i in 0..16 {
                let cx = ix + (i as f32 + 0.5) * outer;
                let t = phase + i as f32 * 0.3;
                let mid = iy + ih * 0.5;
                let high = mid - ih * 0.30 + t.sin() * ih * 0.10;
                let low = mid + ih * 0.30 + t.cos() * ih * 0.10;
                let open = mid + (t * 1.5).cos() * ih * 0.18;
                let close = mid + (t * 2.0).sin() * ih * 0.18;
                out.push(Primitive::Line(LinePrimitive::new(
                    Point::new(cx, high),
                    Point::new(cx, low),
                    wick,
                )));
                let (top, bottom) = (open.min(close), open.max(close));
                out.push(Primitive::filled_rect(
                    Rect::from_xywh(cx - body_w * 0.5, top, body_w, (bottom - top).max(1.0)),
                    Color::rgb(0xa6, 0xe3, 0xa1),
                ));
                points.push(Point::new(cx, mid + (t * 1.5).sin() * ih * 0.15));
            }
            let mut commands = vec![PathCommand::MoveTo(points[0])];
            commands.extend(points[1..].iter().map(|p| PathCommand::LineTo(*p)));
            out.push(Primitive::Path(
                PathPrimitive::new(commands).stroke(Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.5)),
            ));
        }
    }
    assert_eq!(out.len(), 3_840);
    out.truncate(n);
    out
}

fn k4a_pf12_summary(samples: &mut [std::time::Duration]) -> String {
    samples.sort();
    let us = |d: std::time::Duration| d.as_secs_f64() * 1e6;
    let pick = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    format!(
        "min {:>9.1}  p50 {:>9.1}  p90 {:>9.1}  max {:>9.1}",
        us(samples[0]),
        us(pick(0.5)),
        us(pick(0.9)),
        us(samples[samples.len() - 1]),
    )
}

#[test]
#[ignore = "PF-12 measurement: run by hand"]
fn k4a_pf12_measure() {
    use std::time::{Duration, Instant};

    use crate::interaction::ElementId;
    use crate::render::{BoundaryCaptureId, BoundarySlice};

    const WARMUP: usize = 5;
    const SAMPLES: usize = 25;

    let fixture = test_gpu_fixture::TestGpuFixture::try_new()
        .expect("K4a measurements require an available headless GPU adapter");
    println!(
        "profile: {}",
        if cfg!(debug_assertions) {
            "dev (opt-level 1, debug assertions)"
        } else {
            "optimized (no debug assertions)"
        }
    );
    println!("all times in microseconds; {SAMPLES} samples after {WARMUP} warm-up runs");
    let (width, height) = (1200_u32, 800_u32);
    let viewport = Size::new(width as f32, height as f32);
    let (texture, view) = scissor_test_target(&fixture, width, height);

    let time_frame = |renderer: &mut UnifiedRenderer,
                      primitives: &[Primitive],
                      slices: &[BoundarySlice]|
     -> Duration {
        let mut encoder = fixture
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pf12 measure"),
            });
        let started = Instant::now();
        renderer.render(
            &mut encoder,
            &view,
            &texture,
            primitives,
            viewport,
            1.0,
            None,
            slices,
        );
        let took = started.elapsed();
        fixture.queue.submit(std::iter::once(encoder.finish()));
        let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
        renderer.finalize_frame();
        took
    };

    for kind in ["rects", "text", "chart"] {
        println!();
        println!("== body: {kind} ==");
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        // The cold population of this renderer, on a tiny body.
        {
            let primitives = if kind == "chart" {
                k4a_pf12_chart_body(1)
            } else {
                k4a_pf12_body(kind, 1)
            };
            renderer.set_population_budget(Duration::MAX);
            time_frame(&mut renderer, &primitives, &[]);
            let slice = BoundarySlice {
                boundary_id: ElementId::next_unique(),
                capture_id: BoundaryCaptureId::next(),
                start: 0,
                end: 1,
                cache_hit: true,
                replay_delta: None,
            };
            let cache_version =
                boundary_cache::CacheVersion::new(viewport, 1.0, renderer.atlas.generation());
            let white_uv = renderer.atlas.white_uv();
            let started = Instant::now();
            let handled = renderer.try_handle_boundary_slice(
                &slice,
                &primitives,
                white_uv,
                1.0,
                UnifiedVertex::NO_CLIP,
                viewport,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                cache_version,
            );
            println!(
                "cold first population (n=1, handled={handled}): {:.1}",
                started.elapsed().as_secs_f64() * 1e6
            );
            renderer.drop_boundary_entry(slice.boundary_id);
        }
        let sizes: &[usize] = match kind {
            "rects" => &[1, 64, 1_000, 4_000],
            "text" => &[1, 1_000, 4_000],
            _ => &[16, 64, 256, 1_000, 3_840],
        };
        for &n in sizes {
            let n = if kind == "chart" { n.min(3_840) } else { n };
            let primitives = if kind == "chart" {
                k4a_pf12_chart_body(n)
            } else {
                k4a_pf12_body(kind, n)
            };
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
                time_frame(&mut renderer, &primitives, &[]);
            }

            // (a) The population alone: what the gate's `record` is fed.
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
                // Flush the staged buffer writes outside the timed region.
                fixture.queue.submit(std::iter::empty());
                if sample >= WARMUP {
                    population.push(took);
                }
            }
            let vertex_count = vertices.len() + rounded.len() + lines.len() + paths.len();

            // (b) Whole frames (the `render` call only: no submit, no poll).
            let mut plain = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let took = time_frame(&mut renderer, &primitives, &[]);
                if sample >= WARMUP {
                    plain.push(took);
                }
            }
            renderer.set_population_budget(Duration::ZERO);
            let deferred_slice = slice_of(ElementId::next_unique());
            let mut uncached = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let took = time_frame(
                    &mut renderer,
                    &primitives,
                    std::slice::from_ref(&deferred_slice),
                );
                assert!(
                    !renderer
                        .boundary_geometry_cache
                        .contains_key(&deferred_slice.boundary_id)
                );
                if sample >= WARMUP {
                    uncached.push(took);
                }
            }
            renderer.set_population_budget(Duration::MAX);
            let mut populating = Vec::with_capacity(SAMPLES);
            let mut first_hit = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let slice = slice_of(ElementId::next_unique());
                // Restore the full transient layout before each measured population.
                renderer.set_population_budget(Duration::ZERO);
                time_frame(&mut renderer, &primitives, std::slice::from_ref(&slice));
                renderer.set_population_budget(Duration::MAX);
                let took = time_frame(&mut renderer, &primitives, std::slice::from_ref(&slice));
                assert!(
                    renderer
                        .boundary_geometry_cache
                        .contains_key(&slice.boundary_id)
                );
                if sample >= WARMUP {
                    populating.push(took);
                }
                let took = time_frame(&mut renderer, &primitives, std::slice::from_ref(&slice));
                if sample >= WARMUP {
                    first_hit.push(took);
                }
            }
            let replay_slice = slice_of(ElementId::next_unique());
            time_frame(
                &mut renderer,
                &primitives,
                std::slice::from_ref(&replay_slice),
            );
            let mut replay = Vec::with_capacity(SAMPLES);
            for sample in 0..WARMUP + SAMPLES {
                let took = time_frame(
                    &mut renderer,
                    &primitives,
                    std::slice::from_ref(&replay_slice),
                );
                if sample >= WARMUP {
                    replay.push(took);
                }
            }

            println!(
                "n = {n:>5} ({vertex_count} vertices, {segment_count} retained segments: one \
                 slot allocation and two queue writes each)"
            );
            println!(
                "  population alone      {}",
                k4a_pf12_summary(&mut population)
            );
            println!("  frame, no slice       {}", k4a_pf12_summary(&mut plain));
            println!(
                "  frame, uncached slice {}",
                k4a_pf12_summary(&mut uncached)
            );
            println!(
                "  frame, populating     {}",
                k4a_pf12_summary(&mut populating)
            );
            println!(
                "  frame, first hit      {}",
                k4a_pf12_summary(&mut first_hit)
            );
            println!("  frame, replay         {}", k4a_pf12_summary(&mut replay));
        }
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

/// The snapshot alone, without tessellation or paint-bounds measurement.
#[test]
#[ignore = "K4a upload measurement: run by hand"]
fn k4a_snapshot_measure() {
    use std::time::{Duration, Instant};
    let fixture = test_gpu_fixture::TestGpuFixture::try_new().expect("headless GPU");
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (texture, view) = scissor_test_target(&fixture, 1200, 800);
    println!(
        "snapshot only, optimized={}, microseconds; 25 samples after 5 warmups",
        !cfg!(debug_assertions)
    );
    for kind in ["rects", "text", "chart"] {
        let sizes: &[usize] = match kind {
            "rects" => &[1, 64, 1_000, 4_000],
            "text" => &[1, 1_000, 4_000],
            _ => &[16, 64, 256, 1_000, 3_840],
        };
        for &n in sizes {
            let body = if kind == "chart" {
                k4a_pf12_chart_body(n)
            } else {
                k4a_pf12_body(kind, n)
            };
            let slice = hit_slice_over(&body);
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
                vertex_bytes: 0,
            };
            let mut times = Vec::new();
            let mut count = 0;
            for sample in 0..30 {
                let started = Instant::now();
                let segments = renderer
                    .snapshot_boundary_to_gpu(
                        &pre, &vertices, &rounded, &lines, &paths, &indices, &batches,
                    )
                    .expect("snapshot fits");
                let took = started.elapsed();
                count = segments.len();
                for segment in segments {
                    renderer
                        .boundary_buffers
                        .free_vertex(segment.pipeline, segment.vertex_slot);
                    renderer.boundary_buffers.free_index(segment.index_slot);
                }
                fixture.queue.submit(std::iter::empty());
                let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
                if sample >= 5 {
                    times.push(took);
                }
            }
            let bytes = vertices.len() * 36
                + rounded.len() * 100
                + lines.len() * 44
                + paths.len() * 32
                + indices.len() * 4;
            println!(
                "{kind} n={n} segments={count} bytes={bytes} snapshot {}",
                k4a_pf12_summary(&mut times)
            );
        }
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
#[ignore = "K4a paired frame measurement: run by hand"]
fn k4a_surrounded_measure() {
    use crate::layout::Rect;
    use crate::style::Color;
    use std::time::{Duration, Instant};
    let fixture = test_gpu_fixture::TestGpuFixture::try_new().expect("headless GPU");
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let (texture, view) = scissor_test_target(&fixture, 1200, 800);
    let time_frame = |renderer: &mut UnifiedRenderer,
                      primitives: &[Primitive],
                      slice: &crate::render::BoundarySlice| {
        let mut encoder = fixture
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("K4a surrounded measurement"),
            });
        let started = Instant::now();
        renderer.render(
            &mut encoder,
            &view,
            &texture,
            primitives,
            CHART_VIEWPORT,
            1.0,
            None,
            std::slice::from_ref(slice),
        );
        let took = started.elapsed();
        fixture.queue.submit(std::iter::once(encoder.finish()));
        let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
        renderer.finalize_frame();
        took
    };
    for kind in ["rects", "chart"] {
        let n = if kind == "rects" { 1 } else { 3_840 };
        let body = if kind == "rects" {
            k4a_pf12_body(kind, n)
        } else {
            k4a_pf12_chart_body(n)
        };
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
        let mut primitives = context(false);
        primitives.extend(body);
        primitives.extend(context(true));
        let mut populate = Vec::new();
        let mut first_hit = Vec::new();
        for sample in 0..30 {
            let slice = crate::render::BoundarySlice {
                boundary_id: crate::interaction::ElementId::next_unique(),
                capture_id: crate::render::BoundaryCaptureId::next(),
                start: 1_191,
                end: 1_191 + n,
                cache_hit: true,
                replay_delta: None,
            };
            renderer.set_population_budget(Duration::ZERO);
            time_frame(&mut renderer, &primitives, &slice);
            renderer.set_population_budget(Duration::MAX);
            let a = time_frame(&mut renderer, &primitives, &slice);
            assert!(
                renderer
                    .boundary_geometry_cache
                    .contains_key(&slice.boundary_id)
            );
            let b = time_frame(&mut renderer, &primitives, &slice);
            if sample >= 5 {
                populate.push(a);
                first_hit.push(b);
            }
        }
        println!(
            "surrounded {kind} n={n}: 200088 bytes (1191 translucent rects) before and after; microseconds"
        );
        println!("  frame, populating {}", k4a_pf12_summary(&mut populate));
        println!("  frame, first hit  {}", k4a_pf12_summary(&mut first_hit));
    }
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}
