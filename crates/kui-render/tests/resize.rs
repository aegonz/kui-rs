//! R4-3 renderer tests:
//! - max-size `RetainedTarget` with separate drawn `extent` and `texture_size`,
//!   `LoadOp::Load` + scissor fill leaving outer backing texels untouched, and
//!   `blur_clamp_max() == [extent.0 - 1, extent.1 - 1]`,
//! - zero-reallocation live resize sweep inside backing capacity, half-target
//!   damage checked against `extent` (not `texture_size`), and counted growth
//!   past capacity (`reallocations()`),
//! - `shrink_then_grow_shows_no_stale_texel`: composite scissors to `extent`,
//!   fills exposed strips with exact `WindowConfig::clear` sRGB bytes, and
//!   reads 0 stale texels from before the shrink,
//! - `FrameReport::full_reason` reporting every full-redraw cause,
//! - paired CPU + GPU whole-redraw A/B of an 800×600 scene in a 3024×1964
//!   max-size backing texture vs an exact 800×600 target.

mod common;

use std::time::{Duration, Instant};

use common::{Mirror, differing, root_row};
use kui_records::{FrameDelta, Paint, PaletteEntry, QuadRec, RowIndex};
use kui_render::{DeviceShared, FullReason, Outcome, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;

const READ_BOUND: Duration = Duration::from_secs(10);

fn clear_for(color: Color) -> wgpu::Color {
    let [r, g, b, a] = PaletteEntry::from_color(color).rgba.map(f64::from);
    wgpu::Color { r, g, b, a }
}

fn drawable(shared: &DeviceShared, width: u32, height: u32) -> wgpu::Texture {
    shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("resize test drawable"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn read_drawable(shared: &DeviceShared, texture: &wgpu::Texture) -> Vec<u8> {
    let (width, height) = (texture.width(), texture.height());
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("resize test readback"),
        size: u64::from(row) * u64::from(height),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    let index = shared
        .submit(encoder.finish())
        .expect("a live device submits");
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    shared.wait(&index, READ_BOUND).expect("readback completes");
    slice
        .get_mapped_range()
        .expect("mapped")
        .chunks(row as usize)
        .take(height as usize)
        .flat_map(|line| line[..(width * 4) as usize].iter().copied())
        .collect()
}

fn multi_quad_scene(width: u32, height: u32) -> Mirror {
    let (w, h) = (width as f32, height as f32);
    let quads = [
        ([8.0, 6.0, w * 0.55, h * 0.48], Color::rgb(220, 45, 45)),
        (
            [w * 0.28, h * 0.22, w + 16.0, h * 0.78],
            Color::rgba(35, 195, 85, 150),
        ),
        (
            [-4.0, h * 0.58, w * 0.48, h + 6.0],
            Color::rgba(45, 95, 235, 110),
        ),
        (
            [w * 0.65, 4.0, w * 0.94, h * 0.36],
            Color::rgb(245, 235, 190),
        ),
    ];
    Mirror {
        segments: quads
            .iter()
            .map(|&(rect, color)| vec![QuadRec::new(rect, Paint::Literal(color), RowIndex::ZERO)])
            .collect(),
        keys: (0..quads.len() as u64).collect(),
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    }
}

fn solid_scene(width: u32, height: u32, color: Color) -> Mirror {
    Mirror {
        segments: vec![vec![QuadRec::new(
            [0.0, 0.0, width as f32, height as f32],
            Paint::Literal(color),
            RowIndex::ZERO,
        )]],
        keys: vec![0],
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    }
}

/// An oversized retained target draws the exact same pixels as an exact-size
/// target across both whole redraws and damaged partial redraws, exposes
/// `blur_clamp_max() == [extent.0 - 1, extent.1 - 1]`, and loads the attachment
/// under a scissor so texels outside `extent` are left untouched.
#[test]
fn oversized_target_draws_exact_pixels_and_leaves_outer_texels_untouched() {
    let shared = common::shared();
    let clear = clear_for(Color::rgb(30, 60, 90));
    let sentinel = Color::rgb(250, 20, 220);
    let sentinel_bgra = [sentinel.b, sentinel.g, sentinel.r, 255];

    let mut oversized_win = WindowRenderer::new(
        &shared,
        WindowConfig {
            clear,
            ..common::small_config()
        },
    );
    let mut exact_win = WindowRenderer::new(
        &shared,
        WindowConfig {
            clear,
            ..common::small_config()
        },
    );

    let (tex_w, tex_h) = (640, 480);
    let (ext_w, ext_h) = (240, 160);
    let mut oversized = RetainedTarget::with_capacity(&shared, (tex_w, tex_h), (tex_w, tex_h));
    assert_eq!(oversized.texture_size(), (tex_w, tex_h));
    assert_eq!(oversized.reallocations(), 0);

    // Seed the entire 640x480 backing texture with bright magenta sentinel pixels.
    oversized_win.apply(&solid_scene(tex_w, tex_h, sentinel).full());
    oversized_win.render(&oversized);

    // Shrink the drawn extent to 240x160 without reallocating the backing texture.
    assert!(oversized.set_extent(&shared, ext_w, ext_h));
    assert_eq!(oversized.extent(), (ext_w, ext_h));
    assert_eq!(oversized.size(), (ext_w, ext_h));
    assert_eq!(oversized.texture_size(), (tex_w, tex_h));
    assert_eq!(oversized.blur_clamp_max(), [ext_w - 1, ext_h - 1]);
    assert_eq!(oversized.reallocations(), 0);

    let mut mirror = multi_quad_scene(ext_w, ext_h);
    let delta = mirror.full();
    oversized_win.apply(&delta);
    exact_win.apply(&delta);

    let exact = RetainedTarget::new(&shared, ext_w, ext_h);
    let rep_over = oversized_win.render(&oversized);
    let rep_exact = exact_win.render(&exact);
    assert_eq!(rep_over.outcome, Outcome::Full);
    assert_eq!(rep_over.full_reason, Some(FullReason::TargetChanged));
    assert_eq!(rep_exact.outcome, Outcome::Full);
    assert_eq!(rep_exact.full_reason, Some(FullReason::FullDelta));

    // Drawn extent pixels match the exact-size target byte-for-byte.
    let over_px = oversized.read_pixels(&shared);
    let exact_px = exact.read_pixels(&shared);
    assert_eq!(over_px.len(), (ext_w * ext_h * 4) as usize);
    assert_eq!(
        differing(&over_px, &exact_px),
        0,
        "oversized whole redraw must match exact-size target byte-for-byte"
    );

    // Every texel outside [0..ext_w, 0..ext_h] in the backing texture was NOT
    // cleared (proving LoadOp::Load + scissor fill on oversized whole redraw).
    let full_tex = oversized.read_texture_pixels(&shared);
    let mut disturbed_outer = 0usize;
    for y in 0..tex_h {
        for x in 0..tex_w {
            if x >= ext_w || y >= ext_h {
                let at = ((y * tex_w + x) * 4) as usize;
                if full_tex[at..at + 4] != sentinel_bgra {
                    disturbed_outer += 1;
                }
            }
        }
    }
    assert_eq!(
        disturbed_outer, 0,
        "oversized whole redraw must not touch texels outside extent"
    );

    // Partial damaged redraw on the oversized target also uses viewport(extent)
    // and leaves outer texels untouched.
    mirror.segments[3][0] = QuadRec::new(
        [156.0, 4.0, 224.0, 58.0],
        Paint::Literal(Color::rgb(20, 240, 240)),
        RowIndex::ZERO,
    );
    let mut patch = FrameDelta::new();
    mirror.write_segment(&mut patch, 3);
    oversized_win.apply(&patch);
    exact_win.apply(&patch);
    let rep_over_dmg = oversized_win.render(&oversized);
    let rep_exact_dmg = exact_win.render(&exact);
    assert_eq!(rep_over_dmg.outcome, Outcome::Damaged(1));
    assert_eq!(rep_over_dmg.full_reason, None);
    assert_eq!(rep_exact_dmg.outcome, Outcome::Damaged(1));
    assert_eq!(
        differing(&oversized.read_pixels(&shared), &exact.read_pixels(&shared)),
        0,
        "oversized damaged redraw must match exact-size target byte-for-byte"
    );
    let full_tex_after = oversized.read_texture_pixels(&shared);
    let sample_outer = ((300 * tex_w + 400) * 4) as usize;
    assert_eq!(
        &full_tex_after[sample_outer..sample_outer + 4],
        &sentinel_bgra
    );
}

/// Live resize steps inside backing capacity never reallocate, half-target
/// damage is judged against `extent` rather than `texture_size`, and growth
/// past backing capacity (or via `ensure_capacity`) reallocates and increments
/// `reallocations()`.
#[test]
fn live_resize_within_capacity_allocates_nothing_and_growth_past_capacity_is_counted() {
    let shared = common::shared();
    let clear = clear_for(Color::rgb(18, 22, 30));
    let mut window = WindowRenderer::new(
        &shared,
        WindowConfig {
            clear,
            ..common::small_config()
        },
    );
    let mut exact_win = WindowRenderer::new(
        &shared,
        WindowConfig {
            clear,
            ..common::small_config()
        },
    );

    let mut target = RetainedTarget::with_capacity(&shared, (320, 240), (1024, 768));
    let sweep = [
        (200, 150),
        (500, 320),
        (1, 1),
        (1024, 120),
        (180, 768),
        (640, 400),
        (1024, 768),
        (240, 180),
        (800, 600),
        (300, 220),
    ];
    for round in 0..3 {
        for &(w, h) in &sweep {
            assert!(target.set_extent(&shared, w, h));
            assert_eq!(target.extent(), (w, h));
            assert_eq!(target.texture_size(), (1024, 768));
            assert_eq!(target.blur_clamp_max(), [w - 1, h - 1]);
            assert_eq!(target.reallocations(), 0);
            if round == 0 && matches!((w, h), (200, 150) | (640, 400) | (1024, 768)) {
                let delta = multi_quad_scene(w, h).full();
                window.apply(&delta);
                exact_win.apply(&delta);
                window.render(&target);
                let exact = RetainedTarget::new(&shared, w, h);
                exact_win.render(&exact);
                assert_eq!(
                    differing(&target.read_pixels(&shared), &exact.read_pixels(&shared)),
                    0,
                    "resized extent {w}x{h} matches exact-size render"
                );
            }
        }
    }
    // Setting the same extent is a no-op.
    assert!(!target.set_extent(&shared, 300, 220));
    assert_eq!(target.reallocations(), 0);

    // Half-target damage test uses `extent` (200x200 => half = 20,000 px), NOT
    // `texture_size` (1024x768 => half = 393,216 px).
    assert!(target.set_extent(&shared, 200, 200));
    let mut mirror = Mirror {
        segments: vec![vec![QuadRec::new(
            [10.0, 10.0, 160.0, 160.0], // 150x150 = 22,500 px > 20,000 px
            Paint::Literal(Color::rgb(200, 40, 40)),
            RowIndex::ZERO,
        )]],
        keys: vec![0],
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    };
    window.apply(&mirror.full());
    window.render(&target);

    mirror.segments[0][0] = QuadRec::new(
        [10.0, 10.0, 160.0, 160.0],
        Paint::Literal(Color::rgb(40, 200, 40)),
        RowIndex::ZERO,
    );
    let mut patch = FrameDelta::new();
    mirror.write_segment(&mut patch, 0);
    window.apply(&patch);
    let large_report = window.render(&target);
    assert_eq!(large_report.outcome, Outcome::Full);
    assert_eq!(
        large_report.full_reason,
        Some(FullReason::DamageLarge),
        "half-target bound must be computed against extent, not texture_size"
    );

    // Growing past backing capacity reallocates and increments `reallocations()`.
    assert!(target.set_extent(&shared, 1200, 900));
    assert_eq!(target.reallocations(), 1);
    assert_eq!(target.extent(), (1200, 900));
    assert_eq!(target.texture_size(), (1200, 900));
    assert_eq!(target.blur_clamp_max(), [1199, 899]);

    // `ensure_capacity` grows backing texture while preserving drawn `extent`.
    assert!(target.ensure_capacity(&shared, 1400, 1000));
    assert_eq!(target.reallocations(), 2);
    assert_eq!(target.extent(), (1200, 900));
    assert_eq!(target.texture_size(), (1400, 1000));

    // `ensure_capacity` within current backing texture is a 0-alloc no-op.
    assert!(!target.ensure_capacity(&shared, 1000, 800));
    assert_eq!(target.reallocations(), 2);
    assert_eq!(target.texture_size(), (1400, 1000));
}

/// Shrink then grow without redrawing the grown extent: composite scissors to
/// the last drawn `extent` and fills exposed strips with exact clear bytes,
/// reading zero stale texels from the pre-shrink frame.
#[test]
fn shrink_then_grow_shows_no_stale_texel() {
    let shared = common::shared();
    let background = Color::rgb(24, 52, 86);
    let expected_edge = [background.b, background.g, background.r, 255];
    let stale_color = Color::rgb(245, 210, 30);
    let stale_bgra = [stale_color.b, stale_color.g, stale_color.r, 255];

    let mut window = WindowRenderer::new(
        &shared,
        WindowConfig {
            clear: clear_for(background),
            ..common::small_config()
        },
    );
    let mut target = RetainedTarget::with_capacity(&shared, (400, 300), (640, 480));

    // Frame 1: fill 400x300 with bright yellow-orange.
    window.apply(&solid_scene(400, 300, stale_color).full());
    window.render(&target);

    // Frame 2: shrink to 200x150 and draw distinct scene.
    assert!(target.set_extent(&shared, 200, 150));
    assert_eq!(target.reallocations(), 0);
    window.apply(&multi_quad_scene(200, 150).full());
    window.render(&target);
    let shrunk = target.read_pixels(&shared);

    // Confirm backing texture STILL contains stale yellow texels at (300, 200).
    let raw_backing = target.read_texture_pixels(&shared);
    let stale_at = ((200 * 640 + 300) * 4) as usize;
    assert_eq!(&raw_backing[stale_at..stale_at + 4], &stale_bgra);

    // Composite directly onto a 400x300 drawable without growing `target.extent()`.
    let onto = drawable(&shared, 400, 300);
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    window.composite(&mut encoder, &target, &onto);
    shared.submit(encoder.finish());

    let pixels = read_drawable(&shared, &onto);
    let mut stale_hits = 0usize;
    let mut wrong_inside = 0usize;
    for y in 0..300u32 {
        for x in 0..400u32 {
            let at = ((y * 400 + x) * 4) as usize;
            if x < 200 && y < 150 {
                let src = ((y * 200 + x) * 4) as usize;
                if pixels[at..at + 4] != shrunk[src..src + 4] {
                    wrong_inside += 1;
                }
            } else if pixels[at..at + 4] != expected_edge {
                stale_hits += 1;
            }
        }
    }
    assert_eq!(wrong_inside, 0, "top-left 200x150 must match shrunk render");
    assert_eq!(
        stale_hits, 0,
        "right/bottom strips must show exact background colour with 0 stale texels"
    );
}

/// Every full-redraw cause sets the matching `FrameReport::full_reason`, while
/// damaged and identical frames leave `full_reason` as `None`.
#[test]
fn full_reason_reports_every_full_redraw_cause() {
    let shared = common::shared();
    let (mut window, mut target) = (
        WindowRenderer::new(&shared, common::small_config()),
        RetainedTarget::with_capacity(&shared, (200, 200), (400, 400)),
    );

    let mut mirror = Mirror {
        segments: vec![
            vec![QuadRec::new(
                [10.0, 10.0, 30.0, 30.0],
                Paint::Literal(Color::rgb(200, 40, 40)),
                RowIndex::ZERO,
            )],
            vec![QuadRec::new(
                [10.0, 10.0, 170.0, 170.0],
                Paint::Literal(Color::rgb(40, 80, 180)),
                RowIndex::ZERO,
            )],
        ],
        keys: vec![0, 1],
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    };

    // 1. FullDelta on opening FULL frame.
    window.apply(&mirror.full());
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::Full);
    assert_eq!(rep.full_reason, Some(FullReason::FullDelta));

    // Identical frame -> None.
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::IdenticalComposite);
    assert_eq!(rep.full_reason, None);

    // Small damaged frame -> None.
    mirror.segments[0][0] = QuadRec::new(
        [10.0, 10.0, 30.0, 30.0],
        Paint::Literal(Color::rgb(240, 100, 40)),
        RowIndex::ZERO,
    );
    let mut patch = FrameDelta::new();
    mirror.write_segment(&mut patch, 0);
    window.apply(&patch);
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::Damaged(1));
    assert_eq!(rep.full_reason, None);

    // 2. TargetChanged on extent resize.
    assert!(target.set_extent(&shared, 220, 200));
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::Full);
    assert_eq!(rep.full_reason, Some(FullReason::TargetChanged));

    // 3. DamageLarge (> 50% of 220x200).
    mirror.segments[1][0] = QuadRec::new(
        [10.0, 10.0, 170.0, 170.0],
        Paint::Literal(Color::rgb(40, 180, 180)),
        RowIndex::ZERO,
    );
    let mut patch = FrameDelta::new();
    mirror.write_segment(&mut patch, 1);
    window.apply(&patch);
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::Full);
    assert_eq!(rep.full_reason, Some(FullReason::DamageLarge));

    // 4. DamageOverflow (tiny damage ring room).
    window.set_damage_room(0);
    mirror.segments[0][0] = QuadRec::new(
        [10.0, 10.0, 30.0, 30.0],
        Paint::Literal(Color::rgb(40, 240, 40)),
        RowIndex::ZERO,
    );
    let mut patch = FrameDelta::new();
    mirror.write_segment(&mut patch, 0);
    window.apply(&patch);
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::Full);
    assert_eq!(rep.full_reason, Some(FullReason::DamageOverflow));
    window.set_damage_room(u32::MAX);

    // 5. DamageUnbounded (non-finite quad bounds).
    mirror.segments[0][0] = QuadRec::new(
        [10.0, 10.0, f32::INFINITY, 30.0],
        Paint::Literal(Color::rgb(255, 255, 255)),
        RowIndex::ZERO,
    );
    let mut patch = FrameDelta::new();
    mirror.write_segment(&mut patch, 0);
    window.apply(&patch);
    let rep = window.render(&target);
    assert_eq!(rep.outcome, Outcome::Full);
    assert_eq!(rep.full_reason, Some(FullReason::DamageUnbounded));

    // Restore finite quad.
    mirror.segments[0][0] = QuadRec::new(
        [10.0, 10.0, 30.0, 30.0],
        Paint::Literal(Color::rgb(200, 40, 40)),
        RowIndex::ZERO,
    );
    window.apply(&mirror.full());
    window.render(&target);

    // 6. Forced (`render_full` and non-layered encode mode).
    let rep = window.render_full(&target);
    assert_eq!(rep.outcome, Outcome::Full);
    assert_eq!(rep.full_reason, Some(FullReason::Forced));
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}

/// Paired interleaved CPU + GPU comparison (`r4-design.md:41`): whole redraw
/// of an 800×600 scene inside a 3024×1964 max-size backing texture (`LoadOp::Load`
/// + scissor fill + viewport) against an exact 800×600 target (`LoadOp::Clear`).
#[test]
fn max_size_vs_exact_size_whole_redraw_ab() {
    let shared = common::shared();
    let (ext_w, ext_h) = (800, 600);
    let (max_w, max_h) = (3024, 1964);
    let clear = clear_for(Color::rgb(22, 26, 34));
    let config = WindowConfig {
        clear,
        gpu_timing_frames: 128,
        ..common::small_config()
    };

    let mut max_win = WindowRenderer::new(&shared, config);
    let mut exact_win = WindowRenderer::new(&shared, config);
    let max_target = RetainedTarget::with_capacity(&shared, (ext_w, ext_h), (max_w, max_h));
    let exact_target = RetainedTarget::new(&shared, ext_w, ext_h);

    let delta = multi_quad_scene(ext_w, ext_h).full();
    max_win.apply(&delta);
    exact_win.apply(&delta);

    // Warm up pipelines & verify pixel identity first.
    for _ in 0..8 {
        max_win.render_full(&max_target);
        exact_win.render_full(&exact_target);
    }
    assert_eq!(
        differing(
            &max_target.read_pixels(&shared),
            &exact_target.read_pixels(&shared),
        ),
        0,
        "800x600 scene in 3024x1964 backing texture matches exact 800x600 target"
    );

    let mut discard = Vec::new();
    max_win.read_gpu_times(&mut discard);
    exact_win.read_gpu_times(&mut discard);

    const ROUNDS: usize = 6;
    const FRAMES: usize = 40;
    let mut max_cpu_us = Vec::with_capacity(ROUNDS);
    let mut exact_cpu_us = Vec::with_capacity(ROUNDS);
    let mut max_gpu_ms = Vec::new();
    let mut exact_gpu_ms = Vec::new();

    for round in 0..ROUNDS {
        let run_arm = |win: &mut WindowRenderer,
                       target: &RetainedTarget,
                       cpu_out: &mut Vec<f64>,
                       gpu_out: &mut Vec<f64>| {
            let start = Instant::now();
            for _ in 0..FRAMES {
                win.render_full(target);
            }
            let elapsed_us = start.elapsed().as_secs_f64() * 1.0e6 / FRAMES as f64;
            cpu_out.push(elapsed_us);
            win.read_gpu_times(gpu_out);
        };
        if round % 2 == 0 {
            run_arm(
                &mut exact_win,
                &exact_target,
                &mut exact_cpu_us,
                &mut exact_gpu_ms,
            );
            run_arm(&mut max_win, &max_target, &mut max_cpu_us, &mut max_gpu_ms);
        } else {
            run_arm(&mut max_win, &max_target, &mut max_cpu_us, &mut max_gpu_ms);
            run_arm(
                &mut exact_win,
                &exact_target,
                &mut exact_cpu_us,
                &mut exact_gpu_ms,
            );
        }
    }

    let exact_host_us = median(exact_cpu_us);
    let max_host_us = median(max_cpu_us);
    let exact_pass_ms = (!exact_gpu_ms.is_empty()).then(|| median(exact_gpu_ms));
    let max_pass_ms = (!max_gpu_ms.is_empty()).then(|| median(max_gpu_ms));
    println!(
        "R4-3 paired 800x600 whole-redraw A/B ({ROUNDS}x{FRAMES} frames): \
         exact_size(800x600) cpu={exact_host_us:.1} us/f gpu={exact_pass_ms:?} ms | \
         max_size(3024x1964) cpu={max_host_us:.1} us/f gpu={max_pass_ms:?} ms"
    );
}

/// F-409: `DeviceShared::max_texture_dimension_2d()` matches `device().limits()`
/// without querying wgpu per frame, and `RetainedTarget::set_extent` early-returns
/// cleanly with zero reallocations on unchanged (including zero-clamped) extents.
#[test]
fn cached_max_texture_dimension_matches_device_limits_and_set_extent_early_returns() {
    let shared = common::shared();
    let expected = shared.device().limits().max_texture_dimension_2d.max(1);
    assert_eq!(shared.max_texture_dimension_2d(), expected);
    assert!(expected >= 2048, "Metal 2D texture limit is at least 2048");

    let mut target = RetainedTarget::with_capacity(&shared, (320, 240), (640, 480));
    assert!(!target.set_extent(&shared, 320, 240));
    assert_eq!(target.extent(), (320, 240));
    assert_eq!(target.texture_size(), (640, 480));
    assert_eq!(target.reallocations(), 0);

    // Zero dimensions clamp to 1; repeating `(0, 0)` or `(1, 1)` hits the early return.
    assert!(target.set_extent(&shared, 0, 0));
    assert_eq!(target.extent(), (1, 1));
    assert!(!target.set_extent(&shared, 0, 0));
    assert!(!target.set_extent(&shared, 1, 1));
    assert_eq!(target.texture_size(), (640, 480));
    assert_eq!(target.reallocations(), 0);
}
