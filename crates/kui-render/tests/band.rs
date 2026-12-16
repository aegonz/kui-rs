//! Overlay band (`R4-4a`): `Layer::Overlay` segments live in the window's GPU
//! slabs, stay out of `RetainedTarget` and retained damage, draw over the
//! retained composite in the same render pass (0 extra passes, 0 steady-frame
//! allocations), clear cleanly on unmount, and fence subsequent in-place slab
//! writes against the composite submission. Needs the Metal adapter; never
//! skipped.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use common::{OracleScene, busy_pass, differing, root_prop, root_row, to_rgba};
use image::RgbaImage;
use kui_oracle::OracleTolerance;
use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineRec, Paint, PaletteEntry, PropId, QuadRec, RowIndex,
    RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::regions::{AllocRegion, current_index};
use kui_render::{
    DeviceOptions, DeviceShared, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_types::Color;

/// Thread-local counting allocator split by [`AllocRegion`], verifying zero
/// steady-frame allocations in [`AllocRegion::Own`] without cross-talk from
/// parallel test threads.
struct RegionCounting;

thread_local! {
    static OWN_ALLOCS: Cell<u64> = const { Cell::new(0) };
    static OWN_BYTES: Cell<u64> = const { Cell::new(0) };
}

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for RegionCounting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if current_index() == AllocRegion::Own as usize {
            let _ = OWN_ALLOCS.try_with(|c| c.set(c.get() + 1));
            let _ = OWN_BYTES.try_with(|c| c.set(c.get() + layout.size() as u64));
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if current_index() == AllocRegion::Own as usize {
            let _ = OWN_ALLOCS.try_with(|c| c.set(c.get() + 1));
            let _ = OWN_BYTES.try_with(|c| c.set(c.get() + new_size as u64));
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: RegionCounting = RegionCounting;

const READ_BOUND: Duration = Duration::from_secs(10);
const BUSY_ITERATIONS: u32 = 20_000;

fn own_alloc_snapshot() -> (u64, u64) {
    (OWN_ALLOCS.with(Cell::get), OWN_BYTES.with(Cell::get))
}

fn drawable(shared: &DeviceShared, width: u32, height: u32) -> wgpu::Texture {
    shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("band test drawable"),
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

fn encoder(shared: &DeviceShared) -> wgpu::CommandEncoder {
    shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
}

/// Finish `encoder` and submit it on a live device (wgpu 31 returns no
/// index only on a lost one).
fn submit(shared: &DeviceShared, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
    shared
        .submit(encoder.finish())
        .expect("a live device submits")
}

struct DrawableCopy {
    buffer: wgpu::Buffer,
    index: wgpu::SubmissionIndex,
    width: u32,
    height: u32,
    row_bytes: u32,
}

impl DrawableCopy {
    fn queue(shared: &DeviceShared, texture: &wgpu::Texture) -> Self {
        let (width, height) = (texture.width(), texture.height());
        let row_bytes = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("band drawable readback"),
            size: u64::from(row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut copy = encoder(shared);
        copy.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
            },
            texture.size(),
        );
        let index = submit(shared, copy);
        Self {
            buffer,
            index,
            width,
            height,
            row_bytes,
        }
    }

    fn read(self, shared: &DeviceShared) -> Vec<u8> {
        let slice = self.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        shared
            .wait(&self.index, READ_BOUND)
            .expect("drawable readback completes");
        let data = slice.get_mapped_range().expect("mapped readback");
        data.chunks(self.row_bytes as usize)
            .take(self.height as usize)
            .flat_map(|line| line[..(self.width * 4) as usize].iter().copied())
            .collect()
    }
}

fn read_drawable(shared: &DeviceShared, texture: &wgpu::Texture) -> Vec<u8> {
    DrawableCopy::queue(shared, texture).read(shared)
}

fn seg_id(index: u32) -> SegmentId {
    SegmentId::new(index, 0).expect("small segment id")
}

fn header(index: u32, layer: Layer, order_key: u64) -> SegmentHeader {
    SegmentHeader {
        id: seg_id(index),
        layer,
        root_row: RowIndex::ZERO,
        order_key,
        clip_group: 0,
    }
}

fn snapped_quad(rect: [f32; 4], color: Color, row: RowIndex) -> QuadRec {
    QuadRec::new(rect, Paint::Literal(color), row).with_common_flags(flags::SNAP)
}

fn push_quad_seg(
    delta: &mut FrameDelta,
    index: u32,
    layer: Layer,
    order_key: u64,
    rect: [f32; 4],
    color: Color,
    row: RowIndex,
) {
    let mut seg = delta.begin_segment(header(index, layer, order_key));
    seg.push(&[snapped_quad(rect, color, row)]);
    seg.finish();
}

fn all_pixels(pixels: &[u8], color: Color) -> bool {
    pixels
        .chunks(4)
        .all(|p| p == [color.b, color.g, color.r, color.a])
}

fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn composite_and_note(
    shared: &DeviceShared,
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    onto: &wgpu::Texture,
) -> wgpu::SubmissionIndex {
    let mut enc = encoder(shared);
    window.composite(&mut enc, target, onto);
    let idx = submit(shared, enc);
    let noted = window.note_band_submission(idx.clone());
    assert_eq!(noted, window.has_band());
    idx
}

fn build_retained_no_band_scene(w: u32, h: u32, overlay_layer: Layer, key_base: u64) -> FrameDelta {
    let base_color = Color::rgb(210, 35, 45);
    let band_green = Color::rgb(30, 195, 70);
    let band_blue = Color::rgba(40, 100, 240, 140);
    let band_line = Color::rgb(250, 230, 40);
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut delta,
        0,
        Layer::Base,
        10,
        [0.0, 0.0, w as f32, h as f32],
        base_color,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut delta,
        1,
        overlay_layer,
        key_base + 5,
        [16.0, 16.0, 76.0, 76.0],
        band_green,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut delta,
        2,
        overlay_layer,
        key_base + 20,
        [44.0, 44.0, 108.0, 108.0],
        band_blue,
        RowIndex::ZERO,
    );
    let mut seg = delta.begin_segment(header(3, overlay_layer, key_base + 30));
    seg.push(&[LineRec::new(
        [12.0, 114.0],
        [116.0, 114.0],
        4.0,
        Paint::Literal(band_line),
        RowIndex::ZERO,
    )]);
    seg.finish();
    delta
}

/// `RetainedTarget` holds zero overlay-band pixels, while compositing onto a
/// drawable blends all active overlay-band runs (quads, premultiplied alpha,
/// lines) in exact painter's order, pixel-for-pixel identical to an all-base
/// reference window. Transitioning a segment from `Layer::Base` to
/// `Layer::Overlay` removes it from `RetainedTarget` while keeping it on the
/// drawable.
#[test]
fn retained_holds_no_band() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let base_color = Color::rgb(210, 35, 45);

    let (mut ref_win, ref_target) = common::window(&shared, w, h);
    ref_win.apply(&build_retained_no_band_scene(w, h, Layer::Base, 100));
    ref_win.render_full(&ref_target);
    let expected_combined = ref_target.read_pixels(&shared);

    let (mut win, target) = common::window(&shared, w, h);
    win.apply(&build_retained_no_band_scene(w, h, Layer::Overlay, 0));
    let report = win.render(&target);
    assert_eq!(report.outcome, Outcome::Full);
    assert!(win.has_band(), "overlay band is active");
    assert!(win.has_band_work(), "overlay band needs composite present");

    let retained = target.read_pixels(&shared);
    assert!(
        all_pixels(&retained, base_color),
        "RetainedTarget leaked overlay-band pixels"
    );

    let onto = drawable(&shared, w, h);
    composite_and_note(&shared, &mut win, &target, &onto);
    let composited = read_drawable(&shared, &onto);
    assert_eq!(
        differing(&composited, &expected_combined),
        0,
        "composite with overlay band differs from reference"
    );
    assert!(
        differing(&composited, &retained) > 4000,
        "positive control: overlay band visibly drew over retained target"
    );

    // Promoting a Base segment to Overlay removes it from RetainedTarget while
    // keeping it on the drawable.
    let mut delta = FrameDelta::new();
    push_quad_seg(
        &mut delta,
        4,
        Layer::Base,
        15,
        [4.0, 4.0, 12.0, 12.0],
        Color::rgb(255, 255, 255),
        RowIndex::ZERO,
    );
    win.apply(&delta);
    win.render(&target);
    assert_eq!(
        pixel_at(&target.read_pixels(&shared), w, 8, 8),
        [255, 255, 255, 255]
    );
    let mut promote = FrameDelta::new();
    push_quad_seg(
        &mut promote,
        4,
        Layer::Overlay,
        40,
        [4.0, 4.0, 12.0, 12.0],
        Color::rgb(255, 255, 255),
        RowIndex::ZERO,
    );
    win.apply(&promote);
    win.render(&target);
    assert_eq!(
        pixel_at(&target.read_pixels(&shared), w, 8, 8),
        [base_color.b, base_color.g, base_color.r, 255]
    );
    composite_and_note(&shared, &mut win, &target, &onto);
    assert_eq!(
        pixel_at(&read_drawable(&shared, &onto), w, 8, 8),
        [255, 255, 255, 255]
    );
}

fn verify_band_lifecycle_at_scale(shared: &Arc<DeviceShared>, scale: f32) {
    let base_color = Color::rgb(30, 50, 120);
    let band_color = Color::rgba(240, 200, 20, 180);
    let logical = 64u32;
    let px = (logical as f32 * scale) as u32;
    let mut win = WindowRenderer::new(
        shared,
        WindowConfig {
            scale,
            ..common::small_config()
        },
    );
    let target = RetainedTarget::new(shared, px, px);
    let onto = drawable(shared, px, px);

    let clip_prop = PropId::new(1, 0).expect("row 1");
    let clip_row_idx = RowIndex::new(1).expect("row 1");
    let mut clip_row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    clip_row.params = [16.0, 16.0, 48.0, 48.0];

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(scale, 0.0, 0.0));
    full.write_row(clip_prop, clip_row);
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, logical as f32, logical as f32],
        base_color,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 56.0, 56.0],
        band_color,
        clip_row_idx,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert!(win.has_band() && win.has_band_work());

    let retained = target.read_pixels(shared);
    assert!(
        all_pixels(&retained, base_color),
        "scale {scale}: retained holds no band"
    );

    composite_and_note(shared, &mut win, &target, &onto);
    assert!(!win.has_band_work());
    let with_band = read_drawable(shared, &onto);
    let inside = pixel_at(&with_band, px, (32.0 * scale) as u32, (32.0 * scale) as u32);
    let outside = pixel_at(&with_band, px, (10.0 * scale) as u32, (10.0 * scale) as u32);
    let base_bgra = [base_color.b, base_color.g, base_color.r, 255];
    assert_ne!(inside, base_bgra, "scale {scale}: band drew inside clip");
    assert_eq!(outside, base_bgra, "scale {scale}: band clipped outside");

    // Idle with active band draws 0 frames.
    let empty = FrameDelta::new();
    win.apply(&empty);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert!(win.has_band() && !win.has_band_work());

    // Unmount skips retained pass and owes 1 clean clear composite.
    let mut unmount = FrameDelta::new();
    unmount.remove_segment(seg_id(1));
    win.apply(&unmount);
    let r3 = win.render(&target);
    assert_eq!(r3.outcome, Outcome::IdenticalComposite);
    assert_eq!(r3.draws, 0);
    assert!(!win.has_band() && win.has_band_work());

    composite_and_note(shared, &mut win, &target, &onto);
    assert!(!win.has_band_work());
    assert_eq!(
        differing(&read_drawable(shared, &onto), &retained),
        0,
        "scale {scale}: drawable band pixels cleared on unmount"
    );

    // Idle after unmount draws 0 frames.
    win.apply(&empty);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert!(!win.has_band() && !win.has_band_work());
}

/// Headless GPU pixel proof at 1x and 2x:
/// - Clipped overlay band draws over the retained composite in one pass.
/// - Scissor reset lets band draw across the full drawable even when the
///   composited target covers a smaller top-left sub-rect.
/// - Unmounting the band skips the retained pass (`IdenticalComposite`),
///   marks `has_band_work() == true` for exactly one clean composite present
///   that clears the old band pixels from the drawable, and then idle reports
///   `has_band_work() == false` (0 frames drawn).
#[test]
fn band_draws_over_composite_and_clears_on_unmount() {
    let shared = common::shared();
    for scale in [1.0_f32, 2.0_f32] {
        verify_band_lifecycle_at_scale(&shared, scale);
    }

    // Scissor reset verification: composite a smaller target (64x64) onto a
    // 128x128 drawable after globals were uploaded for 128x128; the overlay
    // band quad at [80..112, 80..112] lies past the target's covered rect
    // [0..64, 0..64] and must still draw onto the drawable.
    let (mut win, target_128) = common::window(&shared, 128, 128);
    let target_64 = RetainedTarget::new(&shared, 64, 64);
    let onto_128 = drawable(&shared, 128, 128);
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut delta,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 128.0, 128.0],
        Color::rgb(30, 50, 120),
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut delta,
        1,
        Layer::Overlay,
        0,
        [80.0, 80.0, 112.0, 112.0],
        Color::rgb(250, 40, 200),
        RowIndex::ZERO,
    );
    win.apply(&delta);
    win.render(&target_128);
    composite_and_note(&shared, &mut win, &target_64, &onto_128);
    assert_eq!(
        pixel_at(&read_drawable(&shared, &onto_128), 128, 96, 96),
        [200, 40, 250, 255],
        "composite must reset scissor past target's covered rect before band draw"
    );
}

fn setup_band_tick_window(
    shared: &Arc<DeviceShared>,
    w: u32,
    h: u32,
    base_color: Color,
) -> (WindowRenderer, RetainedTarget, wgpu::Texture) {
    let (mut win, target) = common::window(shared, w, h);
    let onto = drawable(shared, w, h);
    let band_clip_prop = PropId::new(1, 0).expect("row 1");
    let band_clip_idx = RowIndex::new(1).expect("row 1");
    let band_move_prop = PropId::new(2, 0).expect("row 2");
    let band_move_idx = RowIndex::new(2).expect("row 2");

    let mut band_clip = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    band_clip.params = [4.0, 4.0, 124.0, 124.0];
    let band_move = RowLocal::new(Some(band_clip_idx), RowKind::Affine);

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_row(band_clip_prop, band_clip);
    full.write_row(band_move_prop, band_move);
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, w as f32, h as f32],
        base_color,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [10.0, 10.0, 30.0, 30.0],
        Color::rgb(200, 100, 50),
        band_move_idx,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx = composite_and_note(shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("warmup completes");

    let mut delta = FrameDelta::new();
    for warm in 0..2u32 {
        delta.reset();
        let moved = RowLocal::new(Some(band_clip_idx), RowKind::Affine).with_affine([
            [1.0, 0.0],
            [0.0, 1.0],
            [(warm * 2) as f32, 0.0],
        ]);
        delta.write_row(band_move_prop, moved);
        win.apply(&delta);
        assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
        let idx = composite_and_note(shared, &mut win, &target, &onto);
        shared
            .wait(&idx, READ_BOUND)
            .expect("warmup tick completes");
    }
    (win, target, onto)
}

/// Band-only ticks (rewriting an overlay segment, moving an overlay-only
/// affine row, or changing an overlay-only clip row) skip the retained render
/// pass (`Outcome::IdenticalComposite`, 0 retained draws, 0 list rebuilds) and
/// make 0 heap allocations in `AllocRegion::Own` across steady frames.
#[test]
fn band_only_tick_skips_retained_pass_and_allocates_nothing() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let base_color = Color::rgb(20, 40, 60);
    let (mut win, target, onto) = setup_band_tick_window(&shared, w, h, base_color);

    let band_clip_prop = PropId::new(1, 0).expect("row 1");
    let band_clip_idx = RowIndex::new(1).expect("row 1");
    let band_move_prop = PropId::new(2, 0).expect("row 2");
    let band_move_idx = RowIndex::new(2).expect("row 2");

    let (before_ctrl, _) = own_alloc_snapshot();
    {
        let _own = AllocRegion::Own.enter();
        drop(std::hint::black_box(Box::new([42u8; 64])));
    }
    assert!(
        own_alloc_snapshot().0 > before_ctrl,
        "positive control: counting allocator must observe AllocRegion::Own"
    );

    let frames_before = win.counters().frames;
    let identical_before = win.counters().damage.identical_frames;
    let (mut own_allocs, mut own_bytes) = (0u64, 0u64);
    let ticks = 30u32;
    let final_color = Color::rgb(40, 240, 180);
    let mut delta = FrameDelta::new();

    for tick in 0..ticks {
        delta.reset();
        let dx = (tick * 2) as f32;
        if tick.is_multiple_of(2) {
            let color = if tick + 2 >= ticks {
                final_color
            } else {
                Color::rgb(200, (tick * 7) as u8, 90)
            };
            push_quad_seg(
                &mut delta,
                1,
                Layer::Overlay,
                0,
                [10.0, 10.0, 30.0, 30.0],
                color,
                band_move_idx,
            );
        } else {
            let mut c = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
            c.params = [4.0, 4.0, 120.0 + (tick % 4) as f32, 124.0];
            delta.write_row(band_clip_prop, c);
        }
        let moved = RowLocal::new(Some(band_clip_idx), RowKind::Affine).with_affine([
            [1.0, 0.0],
            [0.0, 1.0],
            [dx, 4.0],
        ]);
        delta.write_row(band_move_prop, moved);

        let mut enc = encoder(&shared);
        let (a0, b0) = own_alloc_snapshot();
        win.apply(&delta);
        let report = win.render(&target);
        let needed_present = win.has_band_work();
        win.composite(&mut enc, &target, &onto);
        let still_needed = win.has_band_work();
        let (a1, b1) = own_alloc_snapshot();
        let idx = submit(&shared, enc);
        let (a2, b2) = own_alloc_snapshot();
        win.note_band_submission(idx.clone());
        let (a3, b3) = own_alloc_snapshot();
        own_allocs += (a1 - a0) + (a3 - a2);
        own_bytes += (b1 - b0) + (b3 - b2);
        shared.wait(&idx, READ_BOUND).expect("tick completes");

        assert_eq!(report.outcome, Outcome::IdenticalComposite);
        assert_eq!(
            (
                report.frame,
                report.draws,
                report.instances,
                report.order_bytes
            ),
            (0, 0, 0, 0)
        );
        assert!(!report.lists_built && !report.lists_patched);
        // A frame drawn in rects or not drawn never builds the main lists
        // (F-771): a tick that left them waiting shows here.
        assert!(!win.lists_waiting(), "the main lists stay current");
        assert!(needed_present && !still_needed);
    }

    assert_eq!(win.counters().frames, frames_before);
    assert_eq!(
        win.counters().damage.identical_frames,
        identical_before + u64::from(ticks)
    );
    assert_eq!(
        (own_allocs, own_bytes),
        (0, 0),
        "steady band-only ticks must allocate 0 bytes in AllocRegion::Own"
    );

    let final_px = read_drawable(&shared, &onto);
    assert_eq!(
        pixel_at(&final_px, w, 78, 24),
        [final_color.b, final_color.g, final_color.r, 255]
    );
    assert!(all_pixels(&target.read_pixels(&shared), base_color));
}

/// Overlay-band slab writes are fenced against the composite submission that
/// reads them:
/// - `note_band_submission(idx)` returns `true` when `composite` encoded band
///   draws (and `false` on a second call or on a non-band/empty-band composite).
/// - After `note_band_submission(idx)`, an immediate `apply()` while `idx` is
///   still running on the GPU MUST stage (`!report.in_place`) so Frame N's
///   band pixels are never corrupted; once `idx` finishes, `apply()` returns
///   to zero-copy in-place writes (`report.in_place`).
/// - Across 40 consecutive frames that free retained blocks while a band
///   segment is visible, noted submissions retire freed blocks cleanly without
///   overflowing the free queue.
#[test]
fn band_submission_is_fenced() {
    common::busy_group();
    common::until_busy(band_submission_is_fenced_once);
}

/// A window without a band: `note_band_submission` returns `false` with
/// zero work (part of [`band_submission_is_fenced`]).
fn a_plain_window_notes_no_band(shared: &Arc<DeviceShared>, base_color: Color) {
    let (mut plain_win, plain_target) = common::window(shared, 64, 64);
    let plain_onto = drawable(shared, 64, 64);
    let mut plain_full = FrameDelta::new();
    plain_full.flags.insert(DeltaFlags::FULL);
    plain_full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut plain_full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        base_color,
        RowIndex::ZERO,
    );
    plain_win.apply(&plain_full);
    assert_eq!(plain_win.render(&plain_target).outcome, Outcome::Full);
    let mut plain_enc = encoder(shared);
    plain_win.composite(&mut plain_enc, &plain_target, &plain_onto);
    let plain_idx = submit(shared, plain_enc);
    assert!(
        !plain_win.note_band_submission(plain_idx.clone()),
        "non-band composite must return false from note_band_submission"
    );
    shared
        .wait(&plain_idx, READ_BOUND)
        .expect("plain composite completes");
}

/// One try of [`band_submission_is_fenced`]: `None` when the busy pass had
/// ended by its check.
fn band_submission_is_fenced_once() -> Option<()> {
    let shared = common::shared();
    const SIZE: u32 = 1024;
    // The busy pass's own target: at 512² it runs about 37 ms on an idle
    // GPU (at 1024², about 150 ms). The try counts only when the pass was
    // still running after the apply it proves (`common::running`), so a
    // shorter pass can make a try say nothing, never pass a wrong one.
    const BUSY_SIDE: u32 = 512;
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut win, target) = common::window(&shared, SIZE, SIZE);
    let busy_target = RetainedTarget::new(&shared, BUSY_SIDE, BUSY_SIDE);

    let base_color = Color::rgb(15, 25, 45);
    let (old, new) = (Color::rgb(220, 20, 60), Color::rgb(10, 200, 120));

    a_plain_window_notes_no_band(&shared, base_color);

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, SIZE as f32, SIZE as f32],
        base_color,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [0.0, 0.0, SIZE as f32, SIZE as f32],
        old,
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert!(all_pixels(&target.read_pixels(&shared), base_color));

    // Fence via `note_band_submission` while GPU is busy.
    let drawable_n = drawable(&shared, SIZE, SIZE);
    let drawable_n1 = drawable(&shared, SIZE, SIZE);
    let drawable_n2 = drawable(&shared, SIZE, SIZE);

    let mut enc_n = encoder(&shared);
    busy_pass(&mut enc_n, &busy, &busy_target);
    win.composite(&mut enc_n, &target, &drawable_n);
    let idx_n = submit(&shared, enc_n);
    assert!(
        win.note_band_submission(idx_n.clone()),
        "band composite must return true from note_band_submission"
    );
    assert!(
        !win.note_band_submission(idx_n.clone()),
        "second note_band_submission without a new band composite is a no-op returning false"
    );
    let copy_n = DrawableCopy::queue(&shared, &drawable_n);

    let mut delta_new = FrameDelta::new();
    push_quad_seg(
        &mut delta_new,
        1,
        Layer::Overlay,
        0,
        [0.0, 0.0, SIZE as f32, SIZE as f32],
        new,
        RowIndex::ZERO,
    );
    let rep_busy = win.apply(&delta_new);
    if !common::running(&shared, &idx_n) {
        return None;
    }
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    let idx_n1 = composite_and_note(&shared, &mut win, &target, &drawable_n1);

    assert!(
        !rep_busy.in_place,
        "band composite submission is still in flight, so apply must stage"
    );
    assert!(
        all_pixels(&copy_n.read(&shared), old),
        "Frame N band pixels corrupted: slab write landed in running composite"
    );
    assert!(all_pixels(&read_drawable(&shared, &drawable_n1), new));
    shared
        .wait(&idx_n1, READ_BOUND)
        .expect("Frame N+1 completes");

    let mut delta_old = FrameDelta::new();
    push_quad_seg(
        &mut delta_old,
        1,
        Layer::Overlay,
        0,
        [0.0, 0.0, SIZE as f32, SIZE as f32],
        old,
        RowIndex::ZERO,
    );
    let rep_idle = win.apply(&delta_old);
    assert!(
        rep_idle.in_place,
        "after noted band submission completes, apply returns to in-place writes"
    );
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    let idx_n2 = composite_and_note(&shared, &mut win, &target, &drawable_n2);
    shared
        .wait(&idx_n2, READ_BOUND)
        .expect("Frame N+2 completes");
    assert!(all_pixels(&read_drawable(&shared, &drawable_n2), old));
    Some(())
}

/// Across 40 consecutive frames that free retained blocks while a band segment
/// is visible, noted submissions retire freed blocks cleanly without
/// overflowing the free queue (R4-4a R2).
#[test]
fn band_submission_retires_freed_blocks_across_40_frames() {
    let shared = common::shared();
    let base_color = Color::rgb(15, 25, 45);
    let old = Color::rgb(220, 20, 60);
    let new = Color::rgb(10, 200, 120);
    let small_target = RetainedTarget::new(&shared, 64, 64);
    let small_onto = drawable(&shared, 64, 64);
    let (mut retire_win, _) = common::window(&shared, 64, 64);
    let mut init = FrameDelta::new();
    init.flags.insert(DeltaFlags::FULL);
    init.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut init,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        base_color,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut init,
        1,
        Layer::Overlay,
        0,
        [4.0, 4.0, 24.0, 24.0],
        old,
        RowIndex::ZERO,
    );
    retire_win.apply(&init);
    retire_win.render(&small_target);
    let idx0 = composite_and_note(&shared, &mut retire_win, &small_target, &small_onto);
    shared.wait(&idx0, READ_BOUND).expect("init completes");

    for step in 0..40u32 {
        let mut d = FrameDelta::new();
        let count = if step % 2 == 0 { 8 } else { 1 };
        let mut seg = d.begin_segment(header(1, Layer::Overlay, 0));
        let quads: Vec<QuadRec> = (0..count)
            .map(|k| {
                let x = (k as f32) * 4.0;
                snapped_quad([x, 4.0, x + 3.0, 20.0], new, RowIndex::ZERO)
            })
            .collect();
        seg.push(&quads);
        seg.finish();
        retire_win.apply(&d);
        assert_eq!(
            retire_win.render(&small_target).outcome,
            Outcome::IdenticalComposite
        );
        let idx = composite_and_note(&shared, &mut retire_win, &small_target, &small_onto);
        shared.wait(&idx, READ_BOUND).expect("step completes");
    }
    assert_eq!(retire_win.counters().store.free_queue_waits, 0);
}

/// Calling `apply()` after `composite()` drew overlay band items without a
/// matching `note_band_submission()` call must panic in debug builds (R4-4a R2/R3).
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "note_band_submission")]
fn unnoted_band_composite_panics_in_debug() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 64, 64);
    let onto = drawable(&shared, 64, 64);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        Color::rgb(10, 20, 30),
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(220, 40, 40),
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);

    let mut enc = encoder(&shared);
    win.composite(&mut enc, &target, &onto);
    let idx = submit(&shared, enc);
    shared.wait(&idx, READ_BOUND).expect("composite completes");

    // Deliberately omit `win.note_band_submission(idx)` before next `apply`.
    let mut next = FrameDelta::new();
    push_quad_seg(
        &mut next,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(40, 220, 40),
        RowIndex::ZERO,
    );
    win.apply(&next);
}

/// When the drawable extent differs from the retained target's `FrameGlobals`
/// extent (shrinking, growing, or mixed wider-and-shorter), the overlay band
/// must project with `viewport = globals_extent` and scissor to
/// `covered(globals_extent, drawable)` so band geometry renders at exact 1:1
/// device pixels aligned with the retained layer (never stretched, R4-4a R4).
#[test]
fn band_viewport_matches_globals_when_drawable_differs_from_target() {
    let shared = common::shared();
    let target_ext = (128u32, 128u32);
    let (mut win, target) = common::window(&shared, target_ext.0, target_ext.1);

    let base_color = Color::rgb(20, 30, 50);
    let band_color = Color::rgb(240, 80, 30);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 128.0, 128.0],
        base_color,
        RowIndex::ZERO,
    );
    // Band quad spanning device pixels [32..96, 24..88].
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [32.0, 24.0, 96.0, 88.0],
        band_color,
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);

    let band_bgra = [band_color.b, band_color.g, band_color.r, 255];
    let base_bgra = [base_color.b, base_color.g, base_color.r, 255];
    // `common::window` defaults `clear` to transparent black (`Color::TRANSPARENT`).
    let clear_bgra = [0, 0, 0, 0];

    // 1. Shrinking drawable (80x96 < 128x128): quad must remain unstretched at
    //    x in [32..80), y in [24..88) (if stretched by 80/128 = 0.625, x=24
    //    would erroneously be band_color and x=70 would be base_color!).
    let shrink = drawable(&shared, 80, 96);
    let idx = composite_and_note(&shared, &mut win, &target, &shrink);
    shared.wait(&idx, READ_BOUND).expect("shrink completes");
    let px = read_drawable(&shared, &shrink);
    assert_eq!(
        pixel_at(&px, 80, 24, 50),
        base_bgra,
        "left of quad unstretched"
    );
    assert_eq!(
        pixel_at(&px, 80, 36, 50),
        band_bgra,
        "inside quad unstretched"
    );
    assert_eq!(
        pixel_at(&px, 80, 74, 50),
        band_bgra,
        "right half unstretched"
    );
    assert_eq!(
        pixel_at(&px, 80, 50, 92),
        base_bgra,
        "below quad unstretched"
    );

    // 2. Growing drawable (192x160 > 128x128): quad stays at [32..96, 24..88],
    //    area outside target [128..192] stays clear.
    let grow = drawable(&shared, 192, 160);
    let idx = composite_and_note(&shared, &mut win, &target, &grow);
    shared.wait(&idx, READ_BOUND).expect("grow completes");
    let px = read_drawable(&shared, &grow);
    assert_eq!(pixel_at(&px, 192, 24, 50), base_bgra);
    assert_eq!(pixel_at(&px, 192, 36, 50), band_bgra);
    assert_eq!(pixel_at(&px, 192, 92, 50), band_bgra);
    assert_eq!(pixel_at(&px, 192, 100, 50), base_bgra);
    assert_eq!(pixel_at(&px, 192, 150, 50), clear_bgra);

    // 3. Mixed drawable (160x64: wider and shorter than 128x128).
    let mixed = drawable(&shared, 160, 64);
    let idx = composite_and_note(&shared, &mut win, &target, &mixed);
    shared.wait(&idx, READ_BOUND).expect("mixed completes");
    let px = read_drawable(&shared, &mixed);
    assert_eq!(pixel_at(&px, 160, 24, 40), base_bgra);
    assert_eq!(pixel_at(&px, 160, 36, 40), band_bgra);
    assert_eq!(pixel_at(&px, 160, 92, 40), band_bgra);
    assert_eq!(pixel_at(&px, 160, 100, 40), base_bgra);
    assert_eq!(pixel_at(&px, 160, 140, 40), clear_bgra);
}

/// Overlay<->Base transitions, overlay rekeys + order edits + same-delta
/// remove/reinsert (incremental `O(band)` `BandStore::order`), and FULL reset
/// with live overlay segments.
#[test]
fn band_overlay_base_transitions_rekeys_and_full_reset() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 128, 128);
    let onto = drawable(&shared, 128, 128);

    let bg = Color::rgb(10, 10, 20);
    let red = Color::rgb(230, 30, 30);
    let green = Color::rgb(30, 220, 60);
    let blue = Color::rgb(40, 90, 240);
    let bgra = |c: Color| [c.b, c.g, c.r, 255];
    let sample = |win: &mut WindowRenderer| {
        let idx = composite_and_note(&shared, win, &target, &onto);
        shared.wait(&idx, READ_BOUND).expect("composite completes");
        pixel_at(&read_drawable(&shared, &onto), 128, 48, 48)
    };
    let box_rect = [16.0, 16.0, 96.0, 96.0];

    // 1. Mount base + two overlapping overlay segments (seg 1 key=10 red, seg 2 key=20 green).
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 128.0, 128.0],
        bg,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        10,
        box_rect,
        red,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        2,
        Layer::Overlay,
        20,
        box_rect,
        green,
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert_eq!(sample(&mut win), bgra(green));

    // 2a. Order-preserving rekey on live overlay segment (`write_rekeys_with_band`).
    let mut rekey_only = FrameDelta::new();
    rekey_only.rekey_keeping_order(seg_id(1), 5);
    win.apply(&rekey_only);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert_eq!(sample(&mut win), bgra(green));

    // 2b. Same-delta remove + reinsert of seg 2 (gen 1) plus order_edit swapping
    //     seg 1 above seg 2 (exercises incremental O(band) `sort_band`).
    let mut swap = FrameDelta::new();
    swap.remove_segment(seg_id(2));
    {
        let mut seg = swap.begin_segment(SegmentHeader {
            id: SegmentId::new(2, 1).unwrap(),
            layer: Layer::Overlay,
            order_key: 15,
            root_row: RowIndex::ZERO,
            clip_group: 0,
        });
        seg.push(&[snapped_quad(box_rect, green, RowIndex::ZERO)]);
        seg.finish();
    }
    swap.set_order_key(seg_id(1), 30);
    win.apply(&swap);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert_eq!(
        sample(&mut win),
        bgra(red),
        "seg 1 order_edit(30) must sort above reinserted seg 2(15)"
    );

    // 3. Demote seg 1 Overlay -> Base: retained target holds red; seg 2 draws above it.
    let mut demote = FrameDelta::new();
    push_quad_seg(
        &mut demote,
        1,
        Layer::Base,
        5,
        box_rect,
        red,
        RowIndex::ZERO,
    );
    win.apply(&demote);
    assert_ne!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert_eq!(
        pixel_at(&target.read_pixels(&shared), 128, 48, 48),
        bgra(red)
    );
    assert_eq!(sample(&mut win), bgra(green));

    // 4. FULL reset with a fresh overlay segment (blue).
    let mut reset = FrameDelta::new();
    reset.flags.insert(DeltaFlags::FULL);
    reset.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut reset,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 128.0, 128.0],
        bg,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut reset,
        3,
        Layer::Overlay,
        1,
        box_rect,
        blue,
        RowIndex::ZERO,
    );
    win.apply(&reset);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert!(all_pixels(&target.read_pixels(&shared), bg));
    assert_eq!(sample(&mut win), bgra(blue));
}

/// A base write that compacts the run table moves every live segment's
/// `runs.start` — including overlay-band segments. `Store::refresh_band` must
/// notice the compaction count bump and rebuild `BandStore::painter` so a
/// subsequent row move neither panics nor reads the wrong run (`R4-4a N1`).
#[test]
fn band_survives_base_run_table_compaction_and_row_move() {
    let shared = common::shared();
    let mut cfg = common::small_config();
    cfg.max_runs = 64;
    let mut win = WindowRenderer::new(&shared, cfg);
    let target = RetainedTarget::new(&shared, 128, 128);
    let onto = drawable(&shared, 128, 128);

    let bg = Color::rgb(12, 16, 24);
    let base_fg = Color::rgb(40, 60, 90);
    let band_col = Color::rgb(240, 120, 30);
    let band_prop = PropId::new(1, 0).expect("row 1");
    let band_row = RowIndex::new(1).expect("row 1");

    // Mount base seg 0 with 30 alternating runs FIRST so overlay seg 1 sits at
    // run index 30; shrinking seg 0 and triggering compaction drops runs.len()
    // well below 30 so any stale BandStore::painter[*].run panics out-of-bounds.
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_row(
        band_prop,
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine),
    );
    {
        let mut seg = full.begin_segment(header(0, Layer::Base, 0));
        seg.push(&[
            QuadRec::new([0.0, 0.0, 128.0, 128.0], Paint::Literal(bg), RowIndex::ZERO)
                .with_common_flags(flags::SNAP),
        ]);
        for i in 0..15u32 {
            let y = 100.0 + i as f32;
            seg.push(&[LineRec::new(
                [0.0, y],
                [8.0, y],
                1.0,
                Paint::Literal(base_fg),
                RowIndex::ZERO,
            )]);
            seg.push(&[QuadRec::new(
                [0.0, y, 4.0, y + 1.0],
                Paint::Literal(base_fg),
                RowIndex::ZERO,
            )]);
        }
        seg.finish();
    }
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 40.0, 40.0],
        band_col,
        band_row,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("init completes");

    // Shrink base seg 0 and churn with alternating 1-run / 2-run writes (zero
    // overlay writes) until the run table compacts; overlay seg 1's run moves
    // from index 31 down to index <= 2 while runs.len() drops well below 31.
    let compactions_before = win.counters().store.compactions;
    for step in 0..80u32 {
        let mut churn = FrameDelta::new();
        let mut seg = churn.begin_segment(header(0, Layer::Base, 0));
        seg.push(&[
            QuadRec::new([0.0, 0.0, 128.0, 128.0], Paint::Literal(bg), RowIndex::ZERO)
                .with_common_flags(flags::SNAP),
        ]);
        if step % 2 == 1 {
            seg.push(&[LineRec::new(
                [0.0, 124.0],
                [20.0, 124.0],
                2.0,
                Paint::Literal(base_fg),
                RowIndex::ZERO,
            )]);
        }
        seg.finish();
        win.apply(&churn);
        win.render(&target);
        if win.counters().store.compactions > compactions_before {
            break;
        }
    }
    assert!(
        win.counters().store.compactions > compactions_before,
        "positive control: base churn must compact the run table"
    );
    // Flush any pending present cleanly before moving only the overlay's row.
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("post-compaction draw");

    // Move the overlay's row by (+48, 0) with zero overlay segment writes.
    let mut move_row = FrameDelta::new();
    move_row.write_row(
        band_prop,
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_affine([
            [1.0, 0.0],
            [0.0, 1.0],
            [48.0, 0.0],
        ]),
    );
    win.apply(&move_row);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert!(
        win.has_band_work(),
        "row move after base run-table compaction must mark overlay band dirty"
    );
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("moved draw");
    let px = read_drawable(&shared, &onto);
    assert_eq!(pixel_at(&px, 128, 24, 24), [bg.b, bg.g, bg.r, 255]);
    assert_eq!(
        pixel_at(&px, 128, 24 + 48, 24),
        [band_col.b, band_col.g, band_col.r, 255]
    );
}

/// Calling `render()` directly (render-only frame, e.g. refit) after
/// `composite()` drew overlay band items without a matching
/// `note_band_submission()` must panic in debug builds (`R4-4a N3`).
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "note_band_submission")]
fn unnoted_band_composite_panics_on_render_only_frame() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 64, 64);
    let onto = drawable(&shared, 64, 64);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(220, 40, 40),
        RowIndex::ZERO,
    );
    win.apply(&full);
    win.render(&target);
    let mut enc = encoder(&shared);
    win.composite(&mut enc, &target, &onto);
    let idx = submit(&shared, enc);
    shared.wait(&idx, READ_BOUND).expect("composite completes");
    // Render-only frame without noting submission must trip begin()'s assert.
    win.render(&target);
}

/// A release build never runs unfenced when the host skips
/// `note_band_submission()` (R4-4ab M1, option B): the next frame waits for
/// every submission so far, counts it once, and the frames after a noted
/// composite pay nothing. Run with `cargo test --release`.
#[cfg(not(debug_assertions))]
#[test]
fn unnoted_band_composite_waits_in_release() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 64, 64);
    let onto = drawable(&shared, 64, 64);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        Color::rgb(10, 20, 30),
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(220, 40, 40),
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let before = win.counters().upload;
    assert_eq!(before.unnoted_band_waits, 0);

    // Composite and submit, never note, and do not wait: the next frame's
    // begin must.
    let mut enc = encoder(&shared);
    win.composite(&mut enc, &target, &onto);
    let idx = submit(&shared, enc);
    let last_before = win.last_submission();
    let mut next = FrameDelta::new();
    push_quad_seg(
        &mut next,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(40, 220, 40),
        RowIndex::ZERO,
    );
    win.apply(&next);
    let after = win.counters().upload;
    assert_eq!(after.unnoted_band_waits, 1, "{after:?}");
    assert_eq!(after.upload_waits, before.upload_waits + 1, "{after:?}");
    assert_eq!(after.upload_wait_timeouts, 0, "{after:?}");
    assert_eq!(
        win.last_submission(),
        last_before + 1,
        "the fence's own empty submission stands for the composite"
    );
    // The wait covered the composite: it is done by now.
    shared
        .wait(&idx, Duration::ZERO)
        .expect("the composite completed inside the fallback's wait");
    win.render(&target);
    assert!(
        !win.note_band_submission(idx),
        "the fallback cleared the note"
    );

    // A noted composite: the next frame pays nothing.
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("composite completes");
    win.apply(&FrameDelta::new());
    win.render(&target);
    assert_eq!(win.counters().upload.unnoted_band_waits, 1);
}

/// A band composite whose submit a destroyed device refused (wgpu 31
/// returns no index, before any poll ran the lost callback) leaves its host
/// nothing to note. The refused submit sets the lost flag, so the next
/// frame's begin neither panics in a debug build nor submits a fence: it
/// counts the unnoted composite and moves on.
#[test]
fn a_band_composite_refused_by_an_unreported_destroy_needs_no_note() {
    // Its own device: destroying the shared one would end the other tests.
    let shared = common::device(&DeviceOptions::default());
    let (mut win, target) = common::window(&shared, 64, 64);
    let onto = drawable(&shared, 64, 64);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        Color::rgb(10, 20, 30),
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(220, 40, 40),
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let numbered = win.last_submission();
    let before = win.counters().upload;
    shared.device().destroy();
    assert!(!shared.is_lost(), "no poll has reported the loss yet");

    let mut enc = encoder(&shared);
    win.composite(&mut enc, &target, &onto);
    assert!(
        shared.submit(enc.finish()).is_none(),
        "the destroyed device submits nothing"
    );
    assert!(shared.is_lost(), "the refused submit sets the lost flag");

    // Never noted: there is no index. The next frame's begin must not panic.
    let mut next = FrameDelta::new();
    push_quad_seg(
        &mut next,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(40, 220, 40),
        RowIndex::ZERO,
    );
    win.apply(&next);
    let upload = win.counters().upload;
    assert_eq!(upload.unnoted_band_waits, 1, "{upload:?}");
    assert_eq!(
        upload.upload_waits, before.upload_waits,
        "a lost device waits for nothing: {upload:?}"
    );
    assert_eq!(win.last_submission(), numbered, "no fence was submitted");
}

/// Calling `note_band_submission()` between `apply()` and `render()` of the
/// same frame is unsupported and must panic in debug builds (`R4-4a N3`).
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "between apply and render")]
fn mid_frame_note_band_submission_panics_in_debug() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 64, 64);
    let onto = drawable(&shared, 64, 64);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        Color::rgb(220, 40, 40),
        RowIndex::ZERO,
    );
    win.apply(&full);
    win.render(&target);
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("composite completes");

    // Start a new frame with apply(), then erroneously call note_band_submission before render().
    win.apply(&FrameDelta::new());
    win.note_band_submission(idx);
}

/// `composite_for_capture` renders the overlay band onto an offscreen drawable
/// without clearing `has_band_work()` or arming `note_band_submission` (`N7`),
/// and content loss clears `has_band()` cleanly (`N4`).
#[test]
fn band_capture_composite_preserves_dirty_and_does_not_arm_assert() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 64, 64);
    let capture = drawable(&shared, 64, 64);
    let glass = drawable(&shared, 64, 64);
    let bg = Color::rgb(10, 20, 30);
    let band_col = Color::rgb(240, 60, 120);

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        bg,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Overlay,
        0,
        [16.0, 16.0, 48.0, 48.0],
        band_col,
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert!(win.has_band() && win.has_band_work());

    // Capture composite onto offscreen texture: renders band pixels, keeps
    // has_band_work() == true, and does NOT arm the un-noted present assert.
    let mut enc = encoder(&shared);
    win.composite_for_capture(&mut enc, &target, &capture);
    let idx = submit(&shared, enc);
    shared.wait(&idx, READ_BOUND).expect("capture completes");
    assert_eq!(
        pixel_at(&read_drawable(&shared, &capture), 64, 32, 32),
        [band_col.b, band_col.g, band_col.r, 255]
    );
    assert!(
        win.has_band_work(),
        "capture composite must not steal owed window present"
    );

    // Next apply without note_band_submission must not panic.
    win.apply(&FrameDelta::new());
    win.render(&target);
    assert!(win.has_band_work());

    // Real window present consumes dirty and requires note_band_submission.
    let idx_g = composite_and_note(&shared, &mut win, &target, &glass);
    shared.wait(&idx_g, READ_BOUND).expect("glass completes");
    assert!(!win.has_band_work());

    // Simulated content loss clears has_band() immediately (composite skips band).
    #[cfg(feature = "testing")]
    {
        win.simulate_content_loss();
        assert!(!win.has_band());
    }
}

/// Moving an entry-less viewport row over retained children while an overlay
/// segment is live still damages the retained target accurately (`N8`), and an
/// over-budget overlay segment in the transient region draws cleanly.
#[test]
fn band_entryless_viewport_move_and_transient_band() {
    let shared = common::shared();
    let (mut win, target) = common::window(&shared, 128, 128);
    let onto = drawable(&shared, 128, 128);
    let bg = Color::rgb(12, 18, 28);
    let child_col = Color::rgb(40, 200, 120);
    let band_col = Color::rgb(240, 80, 40);

    let vp_prop = PropId::new(1, 0).expect("vp row");
    let vp_row = RowIndex::new(1).expect("vp row");
    let child_prop = PropId::new(2, 0).expect("child row");
    let child_row = RowIndex::new(2).expect("child row");
    let mut vp_local = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    vp_local.params = [16.0, 16.0, 64.0, 64.0];

    // Retained child lives on child_row under entry-less clip viewport vp_row;
    // an overlay band segment lives on root.
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_row(vp_prop, vp_local);
    full.write_row(child_prop, RowLocal::new(Some(vp_row), RowKind::Affine));
    push_quad_seg(
        &mut full,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 128.0, 128.0],
        bg,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut full,
        1,
        Layer::Base,
        1,
        [0.0, 0.0, 128.0, 128.0],
        child_col,
        child_row,
    );
    push_quad_seg(
        &mut full,
        2,
        Layer::Overlay,
        0,
        [96.0, 96.0, 120.0, 120.0],
        band_col,
        RowIndex::ZERO,
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("init completes");

    // Shrink the entry-less viewport row to [16..40, 16..40] while band is live.
    let mut shrink_vp = FrameDelta::new();
    vp_local.params = [16.0, 16.0, 40.0, 40.0];
    shrink_vp.write_row(vp_prop, vp_local);
    win.apply(&shrink_vp);
    assert_ne!(
        win.render(&target).outcome,
        Outcome::IdenticalComposite,
        "moving an entry-less viewport over retained children must damage target"
    );
    let damaged_px = target.read_pixels(&shared);
    let ref_target = RetainedTarget::new(&shared, 128, 128);
    win.render_full(&ref_target);
    assert_eq!(
        differing(&damaged_px, &ref_target.read_pixels(&shared)),
        0,
        "entry-less viewport damage must match render_full bit-exact"
    );

    // Transient-region overlay band (tight budget forces Place::Transient).
    let mut tight = common::small_config();
    tight.budget_bytes = 1;
    let mut win_t = WindowRenderer::new(&shared, tight);
    let target_t = RetainedTarget::new(&shared, 64, 64);
    let onto_t = drawable(&shared, 64, 64);
    let mut d = FrameDelta::new();
    d.flags.insert(DeltaFlags::FULL);
    d.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_quad_seg(
        &mut d,
        0,
        Layer::Base,
        0,
        [0.0, 0.0, 64.0, 64.0],
        bg,
        RowIndex::ZERO,
    );
    push_quad_seg(
        &mut d,
        1,
        Layer::Overlay,
        0,
        [8.0, 8.0, 32.0, 32.0],
        band_col,
        RowIndex::ZERO,
    );
    win_t.apply(&d);
    assert!(
        win_t.counters().store.over_budget > 0,
        "tight budget placed overlay band segment in transient region"
    );
    assert_eq!(win_t.render(&target_t).outcome, Outcome::Full);
    let idx_t = composite_and_note(&shared, &mut win_t, &target_t, &onto_t);
    shared
        .wait(&idx_t, READ_BOUND)
        .expect("transient completes");
    assert_eq!(
        pixel_at(&read_drawable(&shared, &onto_t), 64, 16, 16),
        [band_col.b, band_col.g, band_col.r, 255]
    );
}

/// Composite `window`'s band over `target` onto `onto` and check the
/// drawable against `scene`'s oracle frame.
fn check_band_against_oracle(
    shared: &DeviceShared,
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    onto: &wgpu::Texture,
    scene: &OracleScene,
    name: &str,
) {
    assert!(window.has_band(), "{name}: the band holds the quads");
    composite_and_note(shared, window, target, onto);
    let drawn = RgbaImage::from_raw(
        scene.width,
        scene.height,
        to_rgba(read_drawable(shared, onto)),
    )
    .expect("width x height pixels");
    let report = scene.oracle().compare(&drawn, OracleTolerance::SDF_EDGES);
    println!("{name}: {report}");
    assert!(report.passed, "{name}: {report}");
}

/// A gradient quad in the overlay band draws with the full quad pipeline
/// (R2a-n). Between two slim band quads it is a band item of its own
/// class, and the drawable matches the oracle's frame of the same records
/// at 1x and 2x. Then the last slim quad turns gradient with its count
/// kept: the class flip rebuilds the band's items, and the frame matches
/// again. A band item drawn slim fills a gradient flat.
#[test]
fn band_gradient_quad_draws_full_against_the_oracle() {
    let shared = common::shared();
    for scale in [1.0_f32, 2.0] {
        let px = (96.0 * scale) as u32;
        let palette = [
            Color::rgb(20, 24, 32),
            Color::rgb(30, 90, 200),
            Color::rgb(250, 200, 10),
            Color::rgba(200, 40, 160, 140),
        ]
        .map(PaletteEntry::from_color)
        .to_vec();
        let mut scene = OracleScene::new(px, px, root_row(scale, 0.0, 0.0), palette);
        let quad = |rect, fill| QuadRec::new(rect, fill, RowIndex::ZERO);
        let last = |gradient: bool| {
            let rect = quad([44.0, 40.0, 90.0, 90.0], Paint::slot(3)).with_radii([10.0; 4]);
            kui_oracle::Item::Quad(if gradient {
                rect.with_gradient(Paint::slot(1), 30.0)
            } else {
                rect
            })
        };
        scene.push([kui_oracle::Item::Quad(quad(
            [0.0, 0.0, 96.0, 96.0],
            Paint::slot(0),
        ))]);
        scene.push([kui_oracle::Item::Quad(
            quad([6.0, 6.0, 50.0, 50.0], Paint::slot(1)).with_radii([6.0; 4]),
        )]);
        scene.push([kui_oracle::Item::Quad(
            quad([20.0, 20.0, 80.0, 72.0], Paint::slot(1))
                .with_gradient(Paint::slot(2), 145.0)
                .with_radii([8.0; 4]),
        )]);
        scene.push([last(false)]);
        let mut window = WindowRenderer::new(
            &shared,
            WindowConfig {
                scale,
                ..common::small_config()
            },
        );
        let target = RetainedTarget::new(&shared, px, px);
        let onto = drawable(&shared, px, px);
        window.apply(&scene.full_with_band(1));
        window.render(&target);
        let name = format!("band gradient at {scale}x");
        check_band_against_oracle(&shared, &mut window, &target, &onto, &scene, &name);

        scene.segments[3] = vec![last(true)];
        let mut flip = FrameDelta::new();
        scene.write_segment_in(&mut flip, 3, Layer::Overlay);
        window.apply(&flip);
        window.render(&target);
        let name = format!("band class flip at {scale}x");
        check_band_against_oracle(&shared, &mut window, &target, &onto, &scene, &name);
    }
}

/// The modal-dim scene (C-dim, design 1.3 §3.9 and flow 15) on a 128 x 128
/// window, drawn and composited once undimmed. Base; a line (key 3) and a
/// toast (key 5) under the modal; an empty segment (key 15); the modal's
/// quad (key 20); a tooltip above it (key 30). The toast, the modal's quad
/// and the tooltip are one kind with adjacent instances, so they join in
/// one item, and only the split keeps the toast out of the modal's.
struct DimScene {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    onto: wgpu::Texture,
    plain: Vec<u8>,
}

const DIM_W: u32 = 128;
const DIM_TOAST: [f32; 4] = [8.0, 8.0, 56.0, 40.0];
const DIM_MODAL: [f32; 4] = [32.0, 48.0, 96.0, 104.0];
const DIM_ABOVE: [f32; 4] = [88.0, 96.0, 120.0, 120.0];
const DIM_KEEP: f32 = 0.6;

fn within([x0, y0, x1, y1]: [f32; 4], x: u32, y: u32) -> bool {
    (x as f32) >= x0 && (x as f32) < x1 && (y as f32) >= y0 && (y as f32) < y1
}

impl DimScene {
    fn new() -> Self {
        let shared = common::shared();
        let (w, h) = (DIM_W, DIM_W);
        let (mut window, target) = common::window(&shared, w, h);
        let onto = drawable(&shared, w, h);
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
        let base = [0.0, 0.0, w as f32, h as f32];
        push_quad_seg(
            &mut delta,
            0,
            Layer::Base,
            0,
            base,
            Color::rgb(200, 120, 40),
            RowIndex::ZERO,
        );
        let toast = Color::rgba(30, 160, 90, 200);
        push_quad_seg(
            &mut delta,
            1,
            Layer::Overlay,
            5,
            DIM_TOAST,
            toast,
            RowIndex::ZERO,
        );
        let mut seg = delta.begin_segment(header(5, Layer::Overlay, 3));
        seg.push(&[LineRec::new(
            [8.0, 44.0],
            [60.0, 44.0],
            2.0,
            Paint::Literal(Color::rgb(240, 220, 60)),
            RowIndex::ZERO,
        )]);
        seg.finish();
        delta.begin_segment(header(4, Layer::Overlay, 15)).finish();
        let modal = Color::rgb(235, 235, 220);
        push_quad_seg(
            &mut delta,
            2,
            Layer::Overlay,
            20,
            DIM_MODAL,
            modal,
            RowIndex::ZERO,
        );
        let above = Color::rgba(40, 60, 230, 180);
        push_quad_seg(
            &mut delta,
            3,
            Layer::Overlay,
            30,
            DIM_ABOVE,
            above,
            RowIndex::ZERO,
        );
        window.apply(&delta);
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        assert_eq!(
            window.band_draw_count(),
            2,
            "the line; the toast, the modal and the tooltip joined"
        );
        composite_and_note(&shared, &mut window, &target, &onto);
        let plain = read_drawable(&shared, &onto);
        Self {
            shared,
            window,
            target,
            onto,
            plain,
        }
    }

    /// Apply a dim of `amount` from `modal`, render (nothing redrawn), and
    /// composite: the drawable's bytes. The composite allocates nothing of
    /// kui-render's own.
    fn dim(&mut self, amount: f32, modal: Option<SegmentId>) -> Vec<u8> {
        let mut delta = FrameDelta::new();
        delta.set_base_dim(amount, modal);
        self.window.apply(&delta);
        assert_eq!(
            self.window.render(&self.target).outcome,
            Outcome::IdenticalComposite,
            "a dim redraws nothing"
        );
        assert!(self.window.has_band_work(), "a dim change owes a composite");
        let before = own_alloc_snapshot();
        let mut enc = encoder(&self.shared);
        self.window.composite(&mut enc, &self.target, &self.onto);
        assert_eq!(
            own_alloc_snapshot(),
            before,
            "a dimmed composite allocates nothing"
        );
        let index = submit(&self.shared, enc);
        self.window.note_band_submission(index);
        assert!(!self.window.has_band_work(), "the composite paid it");
        read_drawable(&self.shared, &self.onto)
    }

    fn plain_at(&self, x: u32, y: u32) -> [u8; 4] {
        pixel_at(&self.plain, DIM_W, x, y)
    }

    /// Under the modal (outside its quad and the tooltip) every pixel is
    /// the plain one dimmed; the modal's quad, and the tooltip over it, are
    /// the plain ones; the tooltip past the modal's edge is undimmed over
    /// the dimmed base, so far from both the plain and the dimmed picture.
    fn expect_split(&self, got: &[u8], what: &str) {
        let lit = |x, y| within(DIM_MODAL, x, y) || within(DIM_ABOVE, x, y);
        let (under, at) = common::worst_over(
            got,
            |x, y| common::dimmed_px(self.plain_at(x, y), DIM_KEEP),
            DIM_W,
            |x, y| !lit(x, y),
        );
        // Two roundings to 8 bits on each side where the toast blends.
        assert!(
            under <= 2,
            "{what}: under the modal, {under} levels off at {at:?}"
        );
        let (over, at) = common::worst_over(
            got,
            |x, y| self.plain_at(x, y),
            DIM_W,
            |x, y| within(DIM_MODAL, x, y),
        );
        assert_eq!(
            over, 0,
            "{what}: the modal and the tooltip over it, off at {at:?}"
        );
        let (x, y) = (112, 112);
        assert!(within(DIM_ABOVE, x, y) && !within(DIM_MODAL, x, y));
        let tip = pixel_at(got, DIM_W, x, y);
        let plain = self.plain_at(x, y);
        let dimmed = common::dimmed_px(plain, DIM_KEEP);
        let off = |a: [u8; 4], b: [u8; 4]| (0..3).map(|c| a[c].abs_diff(b[c])).max();
        assert!(
            off(tip, plain) >= Some(8) && off(tip, dimmed) >= Some(8),
            "{what}: the tooltip past the modal {tip:?}, plain {plain:?}, dimmed {dimmed:?}"
        );
    }
}

/// A modal's dim (C-dim): the base, a toast and a line under the topmost
/// modal take `1 - dim` of their linear colour; the modal and the tooltip
/// above it are drawn as they were. A dim change alone owes a composite,
/// redraws nothing and allocates nothing; it splits the band where the
/// modal starts (one more item: the toast no longer joins the modal), an
/// empty first segment included; a delta without the rider keeps it.
#[test]
fn a_modal_dim_covers_the_base_and_the_band_under_the_modal_only() {
    let mut scene = DimScene::new();
    let dimmed = scene.dim(1.0 - DIM_KEEP, Some(seg_id(2)));
    assert_eq!(scene.window.band_draw_count(), 3, "split at the modal");
    scene.expect_split(&dimmed, "modal at its quad");
    assert_ne!(
        pixel_at(&dimmed, DIM_W, 20, 20),
        scene.plain_at(20, 20),
        "the toast is dimmed"
    );
    assert_ne!(
        pixel_at(&dimmed, DIM_W, 30, 44),
        scene.plain_at(30, 44),
        "the line is dimmed"
    );

    // A delta without the rider keeps the dim.
    let mut quiet = FrameDelta::new();
    quiet.target = kui_records::PresentTime { host_ns: 1 };
    scene.window.apply(&quiet);
    scene.window.render(&scene.target);
    composite_and_note(&scene.shared, &mut scene.window, &scene.target, &scene.onto);
    assert_eq!(
        read_drawable(&scene.shared, &scene.onto),
        dimmed,
        "the dim is kept"
    );

    // The modal starts at its empty segment: the same split.
    let empty_first = scene.dim(1.0 - DIM_KEEP, Some(seg_id(4)));
    assert_eq!(scene.window.band_draw_count(), 3);
    scene.expect_split(&empty_first, "modal at an empty segment");
}

/// A dim that names no modal, or a modal id of another generation, dims
/// the base alone: the opaque modal quad is drawn as it was and the toast
/// is the plain toast over the dimmed base (brighter than the dimmed
/// toast). Back to 0, the composite is exactly the undimmed one.
#[test]
fn a_dim_without_its_modal_dims_the_base_alone_and_0_is_no_dim() {
    let mut scene = DimScene::new();
    let base_only = scene.dim(1.0 - DIM_KEEP, None);
    assert_eq!(scene.window.band_draw_count(), 2, "no split");
    let (modal, at) = common::worst_over(
        &base_only,
        |x, y| scene.plain_at(x, y),
        DIM_W,
        |x, y| within(DIM_MODAL, x, y) && !within(DIM_ABOVE, x, y),
    );
    assert_eq!(
        modal, 0,
        "no modal: the modal quad is undimmed, off at {at:?}"
    );
    let (base, at) = common::worst_over(
        &base_only,
        |x, y| common::dimmed_px(scene.plain_at(x, y), DIM_KEEP),
        DIM_W,
        |x, y| x < 4 && y > 64,
    );
    assert!(
        base <= 1,
        "no modal: the base is dimmed, {base} off at {at:?}"
    );
    let toast = pixel_at(&base_only, DIM_W, 20, 20);
    let dimmed_toast = common::dimmed_px(scene.plain_at(20, 20), DIM_KEEP);
    assert!(
        (0..3).all(|c| toast[c] >= dimmed_toast[c]) && toast != dimmed_toast,
        "no modal: the toast is not dimmed ({toast:?} against {dimmed_toast:?})"
    );

    let stale = SegmentId::new(2, 7).expect("small segment id");
    assert_eq!(
        scene.dim(1.0 - DIM_KEEP, Some(stale)),
        base_only,
        "a stale modal splits nothing"
    );

    let undimmed = scene.dim(0.0, Some(seg_id(2)));
    assert_eq!(undimmed, scene.plain, "a dim of 0 is no dim");
}

/// A dim on a window whose band draws nothing stays owed until a present
/// composite draws it: a second frame rendered before that composite
/// (nothing drawn, nothing presented) does not drop it; a capture does not
/// pay it; the composite does.
#[test]
fn a_dim_stays_owed_until_a_composite_draws_it() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, 32, 32);
    let onto = drawable(&shared, 32, 32);
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    let base = [0.0, 0.0, 32.0, 32.0];
    push_quad_seg(
        &mut delta,
        0,
        Layer::Base,
        0,
        base,
        Color::rgb(90, 140, 200),
        RowIndex::ZERO,
    );
    window.apply(&delta);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    assert!(!window.has_band_work(), "no band, no dim");
    let mut dim = FrameDelta::new();
    dim.set_base_dim(0.5, None);
    window.apply(&dim);
    assert_eq!(window.render(&target).outcome, Outcome::IdenticalComposite);
    assert!(window.has_band_work(), "the dim owes a composite");
    window.apply(&FrameDelta::new());
    window.render(&target);
    assert!(window.has_band_work(), "still owed after a second render");
    let mut capture = encoder(&shared);
    window.composite_for_capture(&mut capture, &target, &onto);
    let index = submit(&shared, capture);
    shared
        .wait(&index, READ_BOUND)
        .expect("the capture completes");
    assert!(window.has_band_work(), "a capture does not pay it");
    window.apply(&FrameDelta::new());
    window.render(&target);
    assert!(
        window.has_band_work(),
        "still owed after a capture and a render: the capture left the debt itself"
    );
    composite_and_note(&shared, &mut window, &target, &onto);
    assert!(!window.has_band_work(), "the composite paid it");
    let dimmed = pixel_at(&read_drawable(&shared, &onto), 32, 16, 16);
    let want = common::dimmed_px([200, 140, 90, 255], 0.5);
    assert!(
        (0..4).all(|c| dimmed[c].abs_diff(want[c]) <= 1),
        "{dimmed:?} against {want:?}"
    );
    window.apply(&FrameDelta::new());
    window.render(&target);
    assert!(
        !window.has_band_work(),
        "paid: a resting dim owes no composite on later frames"
    );
}

/// A present composite between a dim's apply and its render (an owed
/// repaint, say) draws the new amount with the band's old split and pays
/// the dim; the render after it builds the new split, which owes a
/// composite of its own. The early composite is noted after the render, as
/// a host may note it.
#[test]
fn a_new_split_owes_a_composite_after_one_drew_the_dim_early() {
    let mut scene = DimScene::new();
    let mut delta = FrameDelta::new();
    delta.set_base_dim(1.0 - DIM_KEEP, Some(seg_id(2)));
    scene.window.apply(&delta);
    let mut early = encoder(&scene.shared);
    scene
        .window
        .composite(&mut early, &scene.target, &scene.onto);
    let early = submit(&scene.shared, early);
    scene.window.render(&scene.target);
    assert!(scene.window.note_band_submission(early), "the band drew");
    assert_eq!(scene.window.band_draw_count(), 3, "split at the modal");
    assert!(
        scene.window.has_band_work(),
        "the new split owes a composite"
    );
    composite_and_note(&scene.shared, &mut scene.window, &scene.target, &scene.onto);
    assert!(!scene.window.has_band_work(), "the composite paid it");
    let got = read_drawable(&scene.shared, &scene.onto);
    scene.expect_split(&got, "a composite before the render");
}
