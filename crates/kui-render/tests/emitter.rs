//! Overlay-band closed-form emitters (`R4-4b`, `KindId::Emitter`):
//! - `Burst` (instanced `Disc` & `Spark`, ballistic drag & gravity) and `Ring`
//!   (expanding anti-aliased stroke ripple) render at `1x` and `2x` with both
//!   `Over` and `Add` blending inside the composite pass, leaking zero pixels
//!   into `RetainedTarget` (even if an emitter is placed on `Layer::Base`).
//! - Colours are strictly palette-slot `u16` references: a palette write
//!   recolours live emitters with zero segment rewrites.
//! - One-shot emitters expire cleanly at `start_ns + life_ns`, owe 1 clean
//!   clear composite (`Outcome::IdenticalComposite`, 0 retained draws), and
//!   return to 0 idle frames afterwards.
//! - Identical `planned_time_ns` yields bit-identical pixels, and ambient
//!   loops (`EmitterRec::looping`) rebase every 60 s with zero phase drift
//!   over multi-day uptimes; a zero life without the loop bit draws nothing
//!   and wakes nothing.
//! - 60 animated emitter ticks skip the retained pass and allocate 0 bytes in
//!   `AllocRegion::Own`.
//! - Emitter slab writes are fenced against in-flight composite submissions
//!   and grow cleanly past the initial slab capacity.
//!
//! Needs the Metal adapter; never skipped.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use common::{busy_pass, differing, root_prop, root_row};
use kui_records::{
    BurstSpec, DeltaFlags, EmitterBlend, EmitterCurve, EmitterRec, EmitterShape, FrameDelta, Layer,
    MIN_AMBIENT_PERIOD_S, Paint, PaletteEntry, PresentTime, PropId, QuadRec, RingSpec, RowIndex,
    RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::regions::{AllocRegion, current_index};
use kui_render::{DeviceShared, Outcome, RetainedTarget, WindowConfig, WindowRenderer};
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
        label: Some("emitter test drawable"),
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
            label: Some("emitter drawable readback"),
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
        let index = shared.submit(copy.finish()).expect("a live device submits");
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

fn push_backdrop(delta: &mut FrameDelta, w: f32, h: f32, color: Color) {
    let mut seg = delta.begin_segment(header(0, Layer::Base, 0));
    seg.push(&[
        QuadRec::new([0.0, 0.0, w, h], Paint::Literal(color), RowIndex::ZERO)
            .with_common_flags(flags::SNAP),
    ]);
    seg.finish();
}

fn push_emitters(
    delta: &mut FrameDelta,
    index: u32,
    layer: Layer,
    order_key: u64,
    emitters: &[EmitterRec],
) {
    let mut seg = delta.begin_segment(header(index, layer, order_key));
    seg.push(emitters);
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

fn count_changed_in_rect(
    pixels: &[u8],
    width: u32,
    bg: Color,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
) -> usize {
    let bg_px = [bg.b, bg.g, bg.r, bg.a];
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            if pixel_at(pixels, width, x, y) != bg_px {
                count += 1;
            }
        }
    }
    count
}

fn apply_time(window: &mut WindowRenderer, host_ns: u64) {
    let mut delta = FrameDelta::new();
    delta.target = PresentTime { host_ns };
    window.apply(&delta);
}

fn composite_and_note(
    shared: &DeviceShared,
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    onto: &wgpu::Texture,
) -> wgpu::SubmissionIndex {
    let mut enc = encoder(shared);
    window.composite(&mut enc, target, onto);
    let idx = shared.submit(enc.finish()).expect("a live device submits");
    window.note_band_submission(idx.clone());
    idx
}

fn sample_burst(
    anchor: [f32; 2],
    palette_slot: u16,
    shape: EmitterShape,
    blend: EmitterBlend,
    start_ns: u64,
    life_ms: u16,
    row: RowIndex,
) -> EmitterRec {
    EmitterRec::burst(BurstSpec {
        anchor,
        count: 32,
        speed: [40.0, 120.0],
        cone: [0.0, std::f32::consts::TAU],
        gravity: 90.0,
        drag: 1.5,
        size: [7.0, 3.0],
        fade: EmitterCurve::Linear,
        seed: 0x5EED_1234,
        palette_slot,
        blend,
        shape,
        start_ns,
        life_ms,
        row,
    })
}

fn sample_ring(
    anchor: [f32; 2],
    palette_slot: u16,
    blend: EmitterBlend,
    start_ns: u64,
    life_ms: u16,
    row: RowIndex,
) -> EmitterRec {
    EmitterRec::ring(RingSpec {
        anchor,
        from_r: 4.0,
        to_r: 24.0,
        width: [8.0, 8.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot,
        blend,
        start_ns,
        life_ms,
        row,
    })
    .with_alpha(200)
}

fn verify_burst_ring_over_add_at_scale(shared: &Arc<DeviceShared>, scale: f32) {
    let logical = 128u32;
    let px = (logical as f32 * scale) as u32;
    let base = Color::rgb(60, 80, 100);
    let start_ns = 1_000_000_000u64;
    let eval_ns = start_ns + 100_000_000;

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
    let clip_idx = RowIndex::new(1).expect("row 1");
    let mut clip_row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip);
    clip_row.params = [8.0, 8.0, 56.0, 56.0];

    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(root_prop(), root_row(scale, 0.0, 0.0));
    delta.write_row(clip_prop, clip_row);
    delta
        .write_palette(
            1,
            &[
                PaletteEntry::from_color(Color::rgb(245, 30, 30)),
                PaletteEntry::from_color(Color::rgb(30, 220, 245)),
                PaletteEntry::from_color(Color::rgb(0, 170, 0)),
            ],
        )
        .expect("palette write");
    push_backdrop(&mut delta, logical as f32, logical as f32, base);
    // An emitter on Layer::Base MUST be skipped and never leak into RetainedTarget.
    push_emitters(
        &mut delta,
        1,
        Layer::Base,
        1,
        &[sample_ring(
            [64.0, 64.0],
            1,
            EmitterBlend::Over,
            start_ns,
            200,
            RowIndex::ZERO,
        )],
    );
    // Overlay emitters: Disc burst (clipped), Spark burst, Over ring, Add ring.
    push_emitters(
        &mut delta,
        2,
        Layer::Overlay,
        10,
        &[
            sample_burst(
                [32.0, 32.0],
                1,
                EmitterShape::Disc,
                EmitterBlend::Over,
                start_ns,
                200,
                clip_idx,
            ),
            sample_burst(
                [96.0, 32.0],
                2,
                EmitterShape::Spark,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
            sample_ring(
                [32.0, 96.0],
                3,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
            sample_ring(
                [96.0, 96.0],
                3,
                EmitterBlend::Add,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
        ],
    );

    delta.target = PresentTime { host_ns: eval_ns };
    win.apply(&delta);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert!(win.has_band() && win.has_band_work());

    let retained = target.read_pixels(shared);
    assert!(
        all_pixels(&retained, base),
        "scale {scale}: RetainedTarget must hold zero emitter pixels (Base or Overlay)"
    );

    let idx = composite_and_note(shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("composite completes");
    let composited = read_drawable(shared, &onto);
    assert_burst_ring_pixels(&composited, px, scale, base);
}

fn assert_burst_ring_pixels(composited: &[u8], px: u32, scale: f32, base: Color) {
    let half = px / 2;
    let min_px = (20.0 * scale * scale) as usize;
    assert!(
        count_changed_in_rect(composited, px, base, 0, 0, half, half) > min_px,
        "scale {scale}: Disc burst drew visibly in top-left quadrant"
    );
    assert_eq!(
        count_changed_in_rect(
            composited,
            px,
            base,
            0,
            0,
            (7.0 * scale) as u32,
            (7.0 * scale) as u32,
        ),
        0,
        "scale {scale}: Disc burst clipped cleanly outside RowKind::Clip"
    );
    assert!(
        count_changed_in_rect(composited, px, base, half, 0, px, half) > min_px,
        "scale {scale}: Spark burst drew visibly in top-right quadrant"
    );
    assert_eq!(
        pixel_at(
            composited,
            px,
            ((64.0 + 14.0) * scale) as u32,
            (64.0 * scale) as u32,
        ),
        [base.b, base.g, base.r, 255],
        "scale {scale}: Layer::Base emitter must not draw onto drawable either"
    );

    // At t = 100ms / 200ms (u = 0.5), ring radius = lerp(4, 24, 0.5) = 14 logical px.
    let over_px = pixel_at(
        composited,
        px,
        ((32.0 + 14.0) * scale) as u32,
        (96.0 * scale) as u32,
    );
    let add_px = pixel_at(
        composited,
        px,
        ((96.0 + 14.0) * scale) as u32,
        (96.0 * scale) as u32,
    );
    // BGRA layout: [b, g, r, a]. Backdrop is (r=60, g=80, b=100); emitter is pure green.
    assert!(
        over_px[0] < base.b.saturating_sub(15) && over_px[2] < base.r.saturating_sub(10),
        "scale {scale}: Over ring attenuates backdrop R/B (got {over_px:?}, base {base:?})"
    );
    assert!(
        over_px[1] > base.g + 10,
        "scale {scale}: Over ring lifts green channel (got {over_px:?})"
    );
    assert!(
        add_px[0].abs_diff(base.b) <= 2 && add_px[2].abs_diff(base.r) <= 2,
        "scale {scale}: Add ring preserves backdrop R/B without attenuation (got {add_px:?})"
    );
    assert!(
        add_px[1] >= over_px[1] + 6,
        "scale {scale}: Add ring adds strictly brighter green than Over (add={add_px:?}, over={over_px:?})"
    );
}

/// Headless GPU pixel proof at 1x and 2x: `Burst` (`Disc` & `Spark`), `Ring`,
/// `Over` vs `Add` blending, `RowKind::Clip`, and zero leakage into
/// `RetainedTarget` (including for emitters accidentally placed on `Layer::Base`).
#[test]
fn burst_and_ring_render_at_1x_and_2x_with_over_and_add_blending() {
    let shared = common::shared();
    for scale in [1.0_f32, 2.0_f32] {
        verify_burst_ring_over_add_at_scale(&shared, scale);
    }
}

/// Updating a palette slot recolours live `Burst` and `Ring` emitters at the
/// identical pixel footprint with zero segment rewrites (`0` record bytes, `0`
/// `rewrites_in_place`).
#[test]
fn emitter_recolours_via_palette_write_with_zero_segment_rewrites() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let base = Color::rgb(20, 20, 20);
    let bg_px = [base.b, base.g, base.r, base.a];
    let start_ns = 2_000_000_000u64;
    let eval_ns = start_ns + 70_000_000;
    let slot = 12u16;

    let (mut win, target) = common::window(&shared, w, h);
    let onto = drawable(&shared, w, h);

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(slot, &[PaletteEntry::from_color(Color::rgb(245, 25, 25))])
        .expect("palette write");
    push_backdrop(&mut full, w as f32, h as f32, base);
    push_emitters(
        &mut full,
        1,
        Layer::Overlay,
        0,
        &[
            sample_burst(
                [40.0, 64.0],
                slot,
                EmitterShape::Disc,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
            sample_ring(
                [90.0, 64.0],
                slot,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
        ],
    );

    full.target = PresentTime { host_ns: eval_ns };
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx1 = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx1, READ_BOUND).expect("red frame completes");
    let red_img = read_drawable(&shared, &onto);

    let stats_before = win.counters().store;

    // Palette-only delta: zero segments written.
    let mut recolour = FrameDelta::new();
    recolour.target = PresentTime { host_ns: eval_ns };
    recolour
        .write_palette(slot, &[PaletteEntry::from_color(Color::rgb(25, 40, 245))])
        .expect("palette write");
    let rep = win.apply(&recolour);
    assert_eq!(rep.changed_segments, 0);
    assert_eq!(rep.record_bytes, 0);
    win.render(&target);
    assert!(win.has_band_work(), "palette write dirties overlay band");
    let idx2 = composite_and_note(&shared, &mut win, &target, &onto);
    shared
        .wait(&idx2, READ_BOUND)
        .expect("blue frame completes");
    let blue_img = read_drawable(&shared, &onto);

    let stats_after = win.counters().store;
    assert_eq!(
        stats_after.rewrites_in_place,
        stats_before.rewrites_in_place
    );
    assert_eq!(stats_after.record_bytes, stats_before.record_bytes);

    let mut red_dom = 0usize;
    let mut blue_dom = 0usize;
    let mut mask_mismatches = 0usize;
    for (p1, p2) in red_img.chunks(4).zip(blue_img.chunks(4)) {
        let c1 = p1 != bg_px;
        let c2 = p2 != bg_px;
        if c1 != c2 {
            mask_mismatches += 1;
        }
        if c1 {
            // BGRA: p[2] is R, p[0] is B.
            if p1[2] > p1[0].saturating_add(40) {
                red_dom += 1;
            }
            if p2[0] > p2[2].saturating_add(40) {
                blue_dom += 1;
            }
        }
    }
    assert!(red_dom > 200, "red frame lit emitter pixels ({red_dom})");
    assert!(blue_dom > 200, "blue frame lit emitter pixels ({blue_dom})");
    assert!(
        mask_mismatches <= 8,
        "palette recolour preserves emitter footprint (mismatches={mask_mismatches})"
    );
}

/// One-shot emitters do not draw before `start_ns`, draw actively during
/// `[start_ns, start_ns + life_ns)`, expire at `start_ns + life_ns` (skipping
/// the retained pass, owing 1 clean clear composite), and stay completely idle
/// (`has_band_work() == false`, 0 submissions) afterwards. Also verifies clean
/// expiry when a static overlay quad shares the band.
#[test]
fn emitter_expires_cleanly_clears_drawable_and_idles() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let base = Color::rgb(30, 45, 70);
    let start_ns = 5_000_000_000u64;
    let end_ns = start_ns + 200_000_000;

    let (mut win, target) = common::window(&shared, w, h);
    let onto = drawable(&shared, w, h);

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(4, &[PaletteEntry::from_color(Color::rgb(250, 210, 40))])
        .expect("palette write");
    push_backdrop(&mut full, w as f32, h as f32, base);
    push_emitters(
        &mut full,
        1,
        Layer::Overlay,
        0,
        &[
            sample_burst(
                [44.0, 64.0],
                4,
                EmitterShape::Disc,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
            sample_ring(
                [88.0, 64.0],
                4,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
        ],
    );
    full.target = PresentTime {
        host_ns: start_ns - 1,
    };
    win.apply(&full);

    // Before start_ns: delayed future wake at exact start_ns, not drawing yet.
    assert_eq!(win.emitter_wake_ns(true), Some(start_ns));
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    assert!(!win.has_band(), "emitter does not draw before start_ns");
    assert!(
        win.has_band_emitters(),
        "a delayed emitter owes the band a frame at its start"
    );
    let retained = target.read_pixels(&shared);
    assert!(all_pixels(&retained, base));

    // Active window: [start_ns, end_ns).
    apply_time(&mut win, start_ns + 80_000_000);
    let rep_live = win.render(&target);
    assert_eq!(rep_live.outcome, Outcome::IdenticalComposite);
    assert!(win.has_band() && win.has_band_work() && win.has_band_emitters());
    assert_eq!(win.emitter_wake_ns(true), Some(0));
    let idx_live = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx_live, READ_BOUND).expect("live completes");
    assert!(
        differing(&read_drawable(&shared, &onto), &retained) > 150,
        "live emitter visibly drew over retained composite"
    );

    // Exact expiry: 0 retained draws, has_band() == false, owes 1 clear composite.
    apply_time(&mut win, end_ns);
    let rep_exp = win.render(&target);
    assert_eq!(rep_exp.outcome, Outcome::IdenticalComposite);
    assert_eq!(rep_exp.draws, 0);
    assert!(!win.has_band() && win.has_band_work());
    assert_eq!(win.emitter_wake_ns(true), None);
    let idx_clr = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx_clr, READ_BOUND).expect("clear completes");
    assert!(!win.has_band_work());
    assert_eq!(
        differing(&read_drawable(&shared, &onto), &retained),
        0,
        "expired emitter pixels cleared cleanly back to retained target"
    );

    // Post-expiry idle tick: 0 band work, 0 submissions.
    #[cfg(feature = "testing")]
    let sub_before = win.last_submission();
    apply_time(&mut win, end_ns + 16_000_000);
    let rep_idle = win.render(&target);
    assert_eq!(rep_idle.outcome, Outcome::IdenticalComposite);
    assert!(!win.has_band() && !win.has_band_work());
    assert_eq!(win.emitter_wake_ns(true), None);
    assert!(
        !win.has_band_emitters(),
        "an expired and erased emitter owes no frame"
    );
    #[cfg(feature = "testing")]
    assert_eq!(win.last_submission(), sub_before, "idle emits 0 GPU work");

    verify_mixed_quad_and_emitter_expiry(&shared, &mut win, &target, &onto, w, base, end_ns);
}

fn verify_mixed_quad_and_emitter_expiry(
    shared: &Arc<DeviceShared>,
    win: &mut WindowRenderer,
    target: &RetainedTarget,
    onto: &wgpu::Texture,
    w: u32,
    base: Color,
    end_ns: u64,
) {
    // Mixed overlay band: static quad + expiring ring -> expiry clears ring, keeps quad.
    let quad_color = Color::rgb(40, 220, 120);
    let mut mixed = FrameDelta::new();
    mixed.target = PresentTime {
        host_ns: end_ns + 150_000_000,
    };
    let mut seg = mixed.begin_segment(header(2, Layer::Overlay, 10));
    seg.push(&[QuadRec::new(
        [4.0, 4.0, 24.0, 24.0],
        Paint::Literal(quad_color),
        RowIndex::ZERO,
    )
    .with_common_flags(flags::SNAP)]);
    seg.finish();
    push_emitters(
        &mut mixed,
        1,
        Layer::Overlay,
        20,
        &[sample_ring(
            [88.0, 64.0],
            4,
            EmitterBlend::Over,
            end_ns + 100_000_000,
            100,
            RowIndex::ZERO,
        )],
    );
    win.apply(&mixed);
    assert_eq!(win.render(target).outcome, Outcome::IdenticalComposite);
    assert!(win.has_band() && win.has_band_work());
    let idx_m1 = composite_and_note(shared, win, target, onto);
    shared.wait(&idx_m1, READ_BOUND).expect("mixed live");
    assert_ne!(
        pixel_at(&read_drawable(shared, onto), w, 88 + 14, 64),
        [base.b, base.g, base.r, 255]
    );

    apply_time(win, end_ns + 200_000_000);
    assert_eq!(win.render(target).outcome, Outcome::IdenticalComposite);
    assert!(
        win.has_band() && win.has_band_work(),
        "last emitter expiring beside static overlay quad still owes 1 clear composite"
    );
    let idx_m2 = composite_and_note(shared, win, target, onto);
    shared.wait(&idx_m2, READ_BOUND).expect("mixed clear");
    let after_mixed = read_drawable(shared, onto);
    assert_eq!(
        pixel_at(&after_mixed, w, 12, 12),
        [quad_color.b, quad_color.g, quad_color.r, 255]
    );
    assert_eq!(
        pixel_at(&after_mixed, w, 88 + 14, 64),
        [base.b, base.g, base.r, 255]
    );
}

/// `life_ms == 0` builds the two records as loops ([`EmitterRec::looping`]).
fn build_ambient_and_burst_delta(w: u32, h: u32, start_ns: u64, life_ms: u16) -> FrameDelta {
    let looped = |rec: EmitterRec| if life_ms == 0 { rec.looping() } else { rec };
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    delta
        .write_palette(
            7,
            &[
                PaletteEntry::from_color(Color::rgb(255, 120, 40)),
                PaletteEntry::from_color(Color::rgb(90, 210, 255)),
            ],
        )
        .expect("palette write");
    push_backdrop(&mut delta, w as f32, h as f32, Color::rgb(18, 22, 30));
    push_emitters(
        &mut delta,
        1,
        Layer::Overlay,
        0,
        &[
            looped(sample_burst(
                [42.0, 64.0],
                7,
                EmitterShape::Spark,
                EmitterBlend::Add,
                start_ns,
                life_ms,
                RowIndex::ZERO,
            )),
            looped(sample_ring(
                [88.0, 64.0],
                8,
                EmitterBlend::Over,
                start_ns,
                life_ms,
                RowIndex::ZERO,
            ))
            .with_ambient_period_s(1.0),
        ],
    );
    delta
}

/// Two windows evaluated at identical `delta.target` (including 100-day uptime
/// vs low uptime at identical age) produce bit-identical pixels, and ambient
/// loops ([`EmitterRec::looping`]) rebase cleanly every 60 s with zero phase drift
/// over 10 days and without blanking if `planned_ns` steps backward after a
/// rebase.
#[test]
fn emitter_determinism_and_60s_ambient_rebase() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let hundred_days_ns = 100u64 * 86_400 * 1_000_000_000;
    let start_high = hundred_days_ns + 500_000_000;
    let start_low = 1_000_000_000u64;
    let age_ns = 90_000_000u64;

    let mut delta_high = build_ambient_and_burst_delta(w, h, start_high, 250);
    delta_high.target = PresentTime {
        host_ns: start_high + age_ns,
    };
    let mut delta_low = build_ambient_and_burst_delta(w, h, start_low, 250);
    delta_low.target = PresentTime {
        host_ns: start_low + age_ns,
    };
    let (mut win_high, target_high) = common::window(&shared, w, h);
    let (mut win_low, target_low) = common::window(&shared, w, h);
    let onto_high = drawable(&shared, w, h);
    let onto_low = drawable(&shared, w, h);

    win_high.apply(&delta_high);
    win_low.apply(&delta_low);
    win_high.render(&target_high);
    win_low.render(&target_low);
    let idx_h = composite_and_note(&shared, &mut win_high, &target_high, &onto_high);
    let idx_l = composite_and_note(&shared, &mut win_low, &target_low, &onto_low);
    shared.wait(&idx_h, READ_BOUND).expect("win_high completes");
    shared.wait(&idx_l, READ_BOUND).expect("win_low completes");
    let img_high = read_drawable(&shared, &onto_high);
    let img_low = read_drawable(&shared, &onto_low);
    assert_eq!(
        differing(&img_high, &img_low),
        0,
        "100-day uptime must match low-uptime reference bit-for-bit at identical age"
    );
    assert!(
        differing(&img_high, &target_high.read_pixels(&shared)) > 150,
        "positive control: emitters visibly drew at 100-day uptime"
    );

    verify_ambient_rebase_and_backward_replan(&shared, w, h);
}

fn verify_ambient_rebase_and_backward_replan(shared: &Arc<DeviceShared>, w: u32, h: u32) {
    // Ambient loops (`looping()`) across 10 days (864,000 exact 1s cycles).
    // Evaluate 10 ms past a 1 s cycle boundary so a 50 ms backward replan crosses
    // the cycle edge (which would blank without >= 1 s rebase slack).
    let amb_start = 10_000_000_000u64;
    let t1 = amb_start + 1_010_000_000;
    let mut amb_delta = build_ambient_and_burst_delta(w, h, amb_start, 0);
    amb_delta.target = PresentTime { host_ns: t1 };
    let (mut win_amb, target_amb) = common::window(shared, w, h);
    let onto_amb = drawable(shared, w, h);
    win_amb.apply(&amb_delta);
    win_amb.render(&target_amb);
    let idx1 = composite_and_note(shared, &mut win_amb, &target_amb, &onto_amb);
    shared.wait(&idx1, READ_BOUND).expect("t1 completes");
    let px_t1 = read_drawable(shared, &onto_amb);

    let ten_days_ns = 10u64 * 86_400 * 1_000_000_000;
    let t2 = t1 + ten_days_ns;
    apply_time(&mut win_amb, t2);
    assert_eq!(
        win_amb.render(&target_amb).outcome,
        Outcome::IdenticalComposite
    );
    assert!(win_amb.has_band_work());
    assert!(win_amb.emitter_wake_ns(true).is_some());
    let idx2 = composite_and_note(shared, &mut win_amb, &target_amb, &onto_amb);
    shared.wait(&idx2, READ_BOUND).expect("t2 completes");
    let px_t2 = read_drawable(shared, &onto_amb);
    assert_eq!(
        differing(&px_t1, &px_t2),
        0,
        "60 s ambient rebase must preserve exact phase with zero f32 clock drift over 10 days"
    );

    // Stepping planned_ns backward by 50 ms across the cycle boundary right
    // after a 60 s rebase must keep drawing continuously (slack prevents
    // planned_ns < rebased start).
    let t_back = t2 - 50_000_000;
    win_amb.note_replanned_target(PresentTime { host_ns: t_back });
    let idx_back = composite_and_note(shared, &mut win_amb, &target_amb, &onto_amb);
    shared.wait(&idx_back, READ_BOUND).expect("back completes");
    let px_back = read_drawable(shared, &onto_amb);

    let mut ref_delta = build_ambient_and_burst_delta(w, h, amb_start, 0);
    ref_delta.target = PresentTime {
        host_ns: t1 - 50_000_000,
    };
    let (mut win_ref, target_ref) = common::window(shared, w, h);
    let onto_ref = drawable(shared, w, h);
    win_ref.apply(&ref_delta);
    win_ref.render(&target_ref);
    let idx_ref = composite_and_note(shared, &mut win_ref, &target_ref, &onto_ref);
    shared.wait(&idx_ref, READ_BOUND).expect("ref completes");
    assert_eq!(
        differing(&px_back, &read_drawable(shared, &onto_ref)),
        0,
        "post-rebase backward replan must match fresh reference without blanking"
    );
}

fn setup_emitter_tick_window(
    shared: &Arc<DeviceShared>,
    w: u32,
    h: u32,
    base: Color,
    start_ns: u64,
) -> (WindowRenderer, RetainedTarget, wgpu::Texture) {
    let (mut win, target) = common::window(shared, w, h);
    let onto = drawable(shared, w, h);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.target = PresentTime {
        host_ns: start_ns + 16_000_000,
    };
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(2, &[PaletteEntry::from_color(Color::rgb(240, 180, 30))])
        .expect("palette write");
    push_backdrop(&mut full, w as f32, h as f32, base);
    push_emitters(
        &mut full,
        1,
        Layer::Overlay,
        0,
        &[
            sample_burst(
                [48.0, 64.0],
                2,
                EmitterShape::Disc,
                EmitterBlend::Over,
                start_ns,
                2000,
                RowIndex::ZERO,
            ),
            sample_ring(
                [84.0, 64.0],
                2,
                EmitterBlend::Add,
                start_ns,
                2000,
                RowIndex::ZERO,
            ),
        ],
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx = composite_and_note(shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("warmup 0 completes");

    apply_time(&mut win, start_ns + 32_000_000);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    let idx = composite_and_note(shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("warmup 1 completes");
    (win, target, onto)
}

/// 60 animated emitter ticks advancing only `FrameDelta::target` skip the
/// retained render pass (`Outcome::IdenticalComposite`, 0 retained draws, 0
/// list rebuilds), allocate 0 bytes in `AllocRegion::Own`, and visibly animate
/// on the GPU.
#[test]
fn emitter_60_ticks_skip_retained_pass_and_allocate_nothing() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let base = Color::rgb(20, 35, 55);
    let start_ns = 10_000_000_000u64;
    let (mut win, target, onto) = setup_emitter_tick_window(&shared, w, h, base, start_ns);

    // Positive control on the thread-local counting allocator.
    let (before_ctrl, _) = own_alloc_snapshot();
    {
        let _own = AllocRegion::Own.enter();
        drop(std::hint::black_box(Box::new([7u8; 64])));
    }
    assert!(
        own_alloc_snapshot().0 > before_ctrl,
        "positive control: counting allocator must observe AllocRegion::Own"
    );

    let frames_before = win.counters().frames;
    let identical_before = win.counters().damage.identical_frames;
    let (mut own_allocs, mut own_bytes) = (0u64, 0u64);
    let mut frame_tick10 = Vec::new();
    let mut frame_tick40 = Vec::new();
    let ticks = 60u32;
    let mut tick_delta = FrameDelta::new();

    for tick in 0..ticks {
        let planned = start_ns + 50_000_000 + u64::from(tick) * 16_666_667;
        tick_delta.target = PresentTime { host_ns: planned };
        let mut enc = encoder(&shared);
        let (a0, b0) = own_alloc_snapshot();
        win.apply(&tick_delta);
        let report = win.render(&target);
        let needed_present = win.has_band_work();
        win.composite(&mut enc, &target, &onto);
        let still_needed = win.has_band_work();
        let (a1, b1) = own_alloc_snapshot();
        let idx = shared.submit(enc.finish()).expect("a live device submits");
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

        if tick == 10 {
            frame_tick10 = read_drawable(&shared, &onto);
        } else if tick == 40 {
            frame_tick40 = read_drawable(&shared, &onto);
        }
    }

    assert_eq!(win.counters().frames, frames_before);
    assert_eq!(
        win.counters().damage.identical_frames,
        identical_before + u64::from(ticks)
    );
    assert_eq!(
        (own_allocs, own_bytes),
        (0, 0),
        "60 steady emitter ticks must allocate 0 bytes in AllocRegion::Own"
    );
    assert!(
        differing(&frame_tick10, &frame_tick40) > 100,
        "emitter visibly animates across planned_time_ns ticks"
    );
    assert!(all_pixels(&target.read_pixels(&shared), base));
}

/// Emitter slab writes are fenced against in-flight composite submissions, and
/// writing more than the initial 64-record emitter slab grows the slab cleanly.
#[test]
fn emitter_submission_is_fenced_and_slab_grows() {
    common::busy_group();
    common::until_busy(emitter_submission_is_fenced_once);
}

/// One try of [`emitter_submission_is_fenced_and_slab_grows`]: `None` when the
/// busy pass had ended by its check.
fn emitter_submission_is_fenced_once() -> Option<()> {
    let shared = common::shared();
    const SIZE: u32 = 512;
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut win, target) = common::window(&shared, SIZE, SIZE);
    let busy_target = RetainedTarget::new(&shared, SIZE, SIZE);

    let base = Color::rgb(15, 25, 45);
    let start_ns = 1_000_000_000u64;
    let eval_ns = start_ns + 100_000_000;
    let ring_slot = |slot: u16| {
        EmitterRec::ring(RingSpec {
            anchor: [256.0, 256.0],
            from_r: 40.0,
            to_r: 120.0,
            width: [32.0, 32.0],
            ease: EmitterCurve::Linear,
            fade: EmitterCurve::Linear,
            palette_slot: slot,
            blend: EmitterBlend::Over,
            start_ns,
            life_ms: 200,
            row: RowIndex::ZERO,
        })
    };

    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.target = PresentTime { host_ns: eval_ns };
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(
        1,
        &[
            PaletteEntry::from_color(Color::rgb(240, 20, 40)),
            PaletteEntry::from_color(Color::rgb(20, 230, 80)),
        ],
    )
    .expect("palette write");
    push_backdrop(&mut full, SIZE as f32, SIZE as f32, base);
    push_emitters(&mut full, 1, Layer::Overlay, 0, &[ring_slot(1)]);
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);

    let drawable_n = drawable(&shared, SIZE, SIZE);
    let drawable_n1 = drawable(&shared, SIZE, SIZE);
    let mut enc_n = encoder(&shared);
    busy_pass(&mut enc_n, &busy, &busy_target);
    win.composite(&mut enc_n, &target, &drawable_n);
    let idx_n = shared
        .submit(enc_n.finish())
        .expect("a live device submits");
    assert!(win.note_band_submission(idx_n.clone()));
    let copy_n = DrawableCopy::queue(&shared, &drawable_n);

    // Rewrite emitter in place while Frame N composite is still in flight.
    let mut delta_green = FrameDelta::new();
    delta_green.target = PresentTime { host_ns: eval_ns };
    push_emitters(&mut delta_green, 1, Layer::Overlay, 0, &[ring_slot(2)]);
    let rep_busy = win.apply(&delta_green);
    if !common::running(&shared, &idx_n) {
        return None;
    }
    assert!(!rep_busy.in_place, "in-flight composite must force staging");
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    let idx_n1 = composite_and_note(&shared, &mut win, &target, &drawable_n1);

    let px_n = pixel_at(&copy_n.read(&shared), SIZE, 256 + 80, 256);
    let px_n1 = pixel_at(&read_drawable(&shared, &drawable_n1), SIZE, 256 + 80, 256);
    assert!(
        px_n[2] > 150 && px_n[1] < 60,
        "Frame N ring stayed red uncorrupted (got {px_n:?})"
    );
    assert!(
        px_n1[1] > 150 && px_n1[2] < 60,
        "Frame N+1 ring switched to green (got {px_n1:?})"
    );
    shared
        .wait(&idx_n1, READ_BOUND)
        .expect("Frame N+1 completes");

    // Grow past INITIAL_EMITTERS (64) with 80 simultaneous rings.
    let grows_before = win.counters().store.slab_grows;
    let many: Vec<EmitterRec> = (0..80)
        .map(|i| {
            let x = 20.0 + (i % 10) as f32 * 48.0;
            let y = 20.0 + (i / 10) as f32 * 48.0;
            sample_ring([x, y], 2, EmitterBlend::Over, start_ns, 200, RowIndex::ZERO)
        })
        .collect();
    let mut grow_delta = FrameDelta::new();
    grow_delta.target = PresentTime { host_ns: eval_ns };
    push_emitters(&mut grow_delta, 1, Layer::Overlay, 0, &many);
    let rep_grow = win.apply(&grow_delta);
    assert!(
        rep_grow.in_place,
        "emitter slab growth transitions in-place"
    );
    assert!(
        win.counters().store.slab_grows > grows_before,
        "80 emitters grew the initial 64-record emitter slab"
    );
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    #[cfg(feature = "testing")]
    assert_eq!(win.band_draw_count(), 80);
    let onto_grow = drawable(&shared, SIZE, SIZE);
    let idx_g = composite_and_note(&shared, &mut win, &target, &onto_grow);
    shared
        .wait(&idx_g, READ_BOUND)
        .expect("grow draw completes");
    assert!(
        differing(
            &read_drawable(&shared, &onto_grow),
            &target.read_pixels(&shared)
        ) > 2000,
        "80 grown emitters drew cleanly"
    );

    verify_emitter_parts_growth_is_counted(&mut win, &target, start_ns, eval_ns);
    Some(())
}

/// R4-4ab M9: eight more emitter segments grow the band's emitter-part list
/// (it starts empty), and that growth is counted with the other band lists'.
fn verify_emitter_parts_growth_is_counted(
    win: &mut WindowRenderer,
    target: &RetainedTarget,
    start_ns: u64,
    eval_ns: u64,
) {
    let table_before = win.counters().store.table_grows;
    let mut more = FrameDelta::new();
    more.target = PresentTime { host_ns: eval_ns };
    for seg in 10..18u32 {
        let x = 40.0 + (seg - 10) as f32 * 52.0;
        push_emitters(
            &mut more,
            seg,
            Layer::Overlay,
            u64::from(seg),
            &[sample_ring(
                [x, 400.0],
                2,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            )],
        );
    }
    win.apply(&more);
    let table_after = win.counters().store.table_grows;
    assert!(
        table_after > table_before,
        "the emitter-part list's growth is counted ({table_before} -> {table_after})"
    );
    win.render(target);
}

fn srgb_u8_to_linear(c: u8) -> f32 {
    let s = f32::from(c) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(l: f32) -> u8 {
    let c = l.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

fn expected_bgra_over(dst: Color, src: Color, alpha_scale: f32) -> [u8; 4] {
    let a = alpha_scale.clamp(0.0, 1.0);
    let blend = |d: u8, s: u8| {
        let dl = srgb_u8_to_linear(d);
        let sl = srgb_u8_to_linear(s);
        linear_to_srgb_u8(sl * a + dl * (1.0 - a))
    };
    [
        blend(dst.b, src.b),
        blend(dst.g, src.g),
        blend(dst.r, src.r),
        255,
    ]
}

fn expected_bgra_add(dst: Color, src: Color, alpha_scale: f32) -> [u8; 4] {
    let a = alpha_scale.clamp(0.0, 1.0);
    let add = |d: u8, s: u8| {
        let dl = srgb_u8_to_linear(d);
        let sl = srgb_u8_to_linear(s);
        linear_to_srgb_u8(dl + sl * a)
    };
    [add(dst.b, src.b), add(dst.g, src.g), add(dst.r, src.r), 255]
}

fn assert_px_close(got: [u8; 4], want: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        assert!(
            got[ch].abs_diff(want[ch]) <= tol,
            "{label}: channel {ch} got {got:?}, expected {want:?} (tol {tol})"
        );
    }
}

fn cpu_emitter_hash01(seed: u32, idx: u32, ch: u32) -> f32 {
    let mut x = seed ^ idx.wrapping_mul(0x9e37_79b1) ^ ch.wrapping_mul(0x85eb_ca77);
    x = (x ^ (x >> 16)).wrapping_mul(0x7feb_352d);
    x = (x ^ (x >> 15)).wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    ((x >> 8) as f32) * (1.0 / 16_777_216.0)
}

/// Closed-form analytic CPU oracle for both `Ring` (`EaseOut` + `Over`/`Add`)
/// and `Burst` (`Disc`, ballistic drag + gravity + exact PRNG hash) pixels.
#[test]
fn emitter_analytic_cpu_oracle_ring_and_burst() {
    let shared = common::shared();
    let (w, h) = (160u32, 160u32);
    let base = Color::rgb(20, 30, 50);
    let ring_col = Color::rgb(240, 80, 40);
    let burst_col = Color::rgb(40, 220, 160);
    let start_ns = 2_000_000_000u64;
    let eval_ns = start_ns + 100_000_000; // t = 0.1 s

    let (mut win, target) = common::window(&shared, w, h);
    let onto = drawable(&shared, w, h);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.target = PresentTime { host_ns: eval_ns };
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(
        1,
        &[
            PaletteEntry::from_color(ring_col),
            PaletteEntry::from_color(burst_col),
        ],
    )
    .expect("palette write");
    push_backdrop(&mut full, w as f32, h as f32, base);

    // Over ring: anchor (48, 48), u = 0.5, EaseOut(0.5) = 0.875 -> r = 10 + 20*0.875 = 27.5,
    // half_w = 4.0, Linear fade -> alpha = 0.5.
    let over_ring = EmitterRec::ring(RingSpec {
        anchor: [48.0, 48.0],
        from_r: 10.0,
        to_r: 30.0,
        width: [8.0, 8.0],
        ease: EmitterCurve::EaseOut,
        fade: EmitterCurve::Linear,
        palette_slot: 1,
        blend: EmitterBlend::Over,
        start_ns,
        life_ms: 200,
        row: RowIndex::ZERO,
    });
    // Add ring with identical geometry at (112, 48).
    let add_ring = EmitterRec::ring(RingSpec {
        anchor: [112.0, 48.0],
        from_r: 10.0,
        to_r: 30.0,
        width: [8.0, 8.0],
        ease: EmitterCurve::EaseOut,
        fade: EmitterCurve::Linear,
        palette_slot: 1,
        blend: EmitterBlend::Add,
        start_ns,
        life_ms: 200,
        row: RowIndex::ZERO,
    });
    // Single-particle Burst with strong drag=4.0, gravity=200.0, radius=3.0 px
    // at age t_burst = 0.25 s (u = 0.5 -> fade = 0.5): drag shifts the centre
    // ~16 px from an undamped ballistic path (> 5x particle radius).
    let seed = 0xABCD_1234u32;
    let burst_start = eval_ns - 250_000_000;
    let burst = EmitterRec::burst(BurstSpec {
        anchor: [24.0, 110.0],
        count: 1,
        speed: [160.0, 200.0],
        cone: [0.25, 0.6],
        gravity: 200.0,
        drag: 4.0,
        size: [6.0, 6.0],
        fade: EmitterCurve::Linear,
        seed,
        palette_slot: 2,
        blend: EmitterBlend::Over,
        shape: EmitterShape::Disc,
        start_ns: burst_start,
        life_ms: 500,
        row: RowIndex::ZERO,
    });
    push_emitters(
        &mut full,
        1,
        Layer::Overlay,
        0,
        &[over_ring, add_ring, burst],
    );

    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx = composite_and_note(&shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("oracle completes");
    let img = read_drawable(&shared, &onto);

    let bg_px = [base.b, base.g, base.r, 255];
    // Over ring peak at x = 48 + 27 = 75 (centre 75.5, 48.5; dist = 27.504 -> inside [23.5, 31.5]).
    assert_px_close(
        pixel_at(&img, w, 75, 48),
        expected_bgra_over(base, ring_col, 0.5),
        1,
        "Over ring peak pixel",
    );
    assert_eq!(pixel_at(&img, w, 48, 48), bg_px, "Ring hole untouched");
    assert_eq!(
        pixel_at(&img, w, 48 - 36, 48),
        bg_px,
        "Ring exterior untouched"
    );
    // Add ring peak at (112 + 27, 48).
    assert_px_close(
        pixel_at(&img, w, 139, 48),
        expected_bgra_add(base, ring_col, 0.5),
        1,
        "Add ring peak pixel",
    );

    // Analytic ballistic Burst particle 0 at t = 0.25 s (u = 0.5 -> fade = 0.5).
    let angle = 0.25_f32 + (cpu_emitter_hash01(seed, 0, 0) - 0.5) * 0.6;
    let vel = 160.0_f32 + (200.0 - 160.0) * cpu_emitter_hash01(seed, 0, 1);
    let travel = (1.0 - (-4.0_f32 * 0.25).exp()) / 4.0;
    let cx = 24.0 + angle.cos() * vel * travel;
    let cy = 110.0 + angle.sin() * vel * travel + 0.5 * 200.0 * 0.25 * 0.25;
    assert_px_close(
        pixel_at(&img, w, cx.floor() as u32, cy.floor() as u32),
        expected_bgra_over(base, burst_col, 0.5),
        1,
        "Burst particle analytic centre pixel",
    );
    assert_eq!(
        pixel_at(&img, w, 24, 110),
        bg_px,
        "Burst anchor vacated once particle travelled away"
    );
}

/// Incremental emitter additions, ticks, in-place rewrites, and slab growth
/// produce bit-identical pixels to a fresh window initialized at the same
/// `PresentTime`.
#[test]
fn emitter_incremental_matches_fresh_across_ticks_rewrites_and_grow() {
    let shared = common::shared();
    let (w, h) = (128u32, 128u32);
    let base = Color::rgb(22, 30, 44);
    let start_ns = 3_000_000_000u64;
    let eval_ns = start_ns + 120_000_000;

    let final_emitters = [
        sample_burst(
            [42.0, 56.0],
            1,
            EmitterShape::Spark,
            EmitterBlend::Add,
            start_ns,
            300,
            RowIndex::ZERO,
        ),
        sample_ring(
            [86.0, 72.0],
            2,
            EmitterBlend::Over,
            start_ns,
            300,
            RowIndex::ZERO,
        ),
    ];

    // Window A: FULL backdrop only, then incremental emitter mount, ticks,
    // slab growth (>64), rewrite, and final emitter set.
    let (mut win_inc, target_inc) = common::window(&shared, w, h);
    let onto_inc = drawable(&shared, w, h);
    let mut base_full = FrameDelta::new();
    base_full.flags.insert(DeltaFlags::FULL);
    base_full.target = PresentTime { host_ns: start_ns };
    base_full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    base_full
        .write_palette(
            1,
            &[
                PaletteEntry::from_color(Color::rgb(255, 160, 40)),
                PaletteEntry::from_color(Color::rgb(70, 200, 255)),
            ],
        )
        .expect("palette write");
    push_backdrop(&mut base_full, w as f32, h as f32, base);
    win_inc.apply(&base_full);
    assert_eq!(win_inc.render(&target_inc).outcome, Outcome::Full);

    // Incremental mount + slab growth (72 emitters).
    let mut grow = FrameDelta::new();
    grow.target = PresentTime {
        host_ns: start_ns + 40_000_000,
    };
    let bulk: Vec<EmitterRec> = (0..72)
        .map(|i| {
            sample_ring(
                [16.0 + (i % 8) as f32 * 12.0, 16.0 + (i / 8) as f32 * 12.0],
                1,
                EmitterBlend::Over,
                start_ns,
                300,
                RowIndex::ZERO,
            )
        })
        .collect();
    push_emitters(&mut grow, 1, Layer::Overlay, 5, &bulk);
    win_inc.apply(&grow);
    assert_eq!(
        win_inc.render(&target_inc).outcome,
        Outcome::IdenticalComposite
    );
    let idx_g = composite_and_note(&shared, &mut win_inc, &target_inc, &onto_inc);
    shared.wait(&idx_g, READ_BOUND).expect("grow tick");

    // Rewrite segment 1 to final 2 emitters, then tick forward to eval_ns.
    let mut rewrite = FrameDelta::new();
    rewrite.target = PresentTime {
        host_ns: start_ns + 80_000_000,
    };
    push_emitters(&mut rewrite, 1, Layer::Overlay, 5, &final_emitters);
    win_inc.apply(&rewrite);
    win_inc.render(&target_inc);
    let idx_r = composite_and_note(&shared, &mut win_inc, &target_inc, &onto_inc);
    shared.wait(&idx_r, READ_BOUND).expect("rewrite tick");

    apply_time(&mut win_inc, eval_ns);
    assert_eq!(
        win_inc.render(&target_inc).outcome,
        Outcome::IdenticalComposite
    );
    let idx_inc = composite_and_note(&shared, &mut win_inc, &target_inc, &onto_inc);
    shared.wait(&idx_inc, READ_BOUND).expect("inc final");

    // Window B: fresh FULL delta with identical final state at eval_ns.
    let (mut win_fresh, target_fresh) = common::window(&shared, w, h);
    let onto_fresh = drawable(&shared, w, h);
    let mut fresh = base_full;
    fresh.target = PresentTime { host_ns: eval_ns };
    push_emitters(&mut fresh, 1, Layer::Overlay, 5, &final_emitters);
    win_fresh.apply(&fresh);
    assert_eq!(win_fresh.render(&target_fresh).outcome, Outcome::Full);
    let idx_fresh = composite_and_note(&shared, &mut win_fresh, &target_fresh, &onto_fresh);
    shared.wait(&idx_fresh, READ_BOUND).expect("fresh final");

    assert_eq!(
        differing(
            &read_drawable(&shared, &onto_inc),
            &read_drawable(&shared, &onto_fresh)
        ),
        0,
        "incremental emitter history must match fresh window bit-for-bit"
    );
    assert_eq!(
        differing(
            &target_inc.read_pixels(&shared),
            &target_fresh.read_pixels(&shared)
        ),
        0,
        "retained targets must match bit-for-bit"
    );
}

/// Verifies the full wake contract (`R2` final-erase guarantee, Owner `10:01`
/// occlusion suppression for loops, Owner `10:06` slow vs fast perceptual-step
/// cadence), `note_replanned_target` between `render` and `composite`, `0.05 s`
/// ambient period clamp parity, and `count == 0` / zero-size / NaN safety.
#[test]
fn emitter_wake_contract_replan_period_and_zero_safety() {
    let shared = common::shared();
    verify_final_erase_wake_contract(&shared);
    verify_occlusion_and_perceptual_loop_wake_contract(&shared);
    verify_note_replanned_target_between_render_and_composite(&shared);
    verify_min_period_clamp_parity(&shared);
    verify_degenerate_emitter_safety(&shared);
    verify_zero_life_without_loop_bit_has_expired(&shared);
}

fn verify_final_erase_wake_contract(shared: &Arc<DeviceShared>) {
    let (w, h) = (96u32, 96u32);
    let base = Color::rgb(16, 20, 28);
    let start_ns = 10_000_000_000u64;
    let (mut win, target) = common::window(shared, w, h);
    let onto = drawable(shared, w, h);

    // Non-band window returns None immediately.
    assert_eq!(win.emitter_wake_ns(true), None);
    assert_eq!(win.emitter_wake_ns(false), None);

    // A delayed one-shot wakes at its start while visible, never while
    // hidden.
    let mut delayed = FrameDelta::new();
    delayed.flags.insert(DeltaFlags::FULL);
    delayed.target = PresentTime {
        host_ns: start_ns - 40_000_000,
    };
    delayed.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_backdrop(&mut delayed, w as f32, h as f32, base);
    push_emitters(
        &mut delayed,
        1,
        Layer::Overlay,
        0,
        &[sample_ring(
            [48.0, 48.0],
            1,
            EmitterBlend::Over,
            start_ns,
            200,
            RowIndex::ZERO,
        )],
    );
    win.apply(&delayed);
    win.render(&target);
    assert_eq!(win.emitter_wake_ns(true), Some(start_ns));
    assert_eq!(
        win.emitter_wake_ns(false),
        None,
        "a hidden window never wakes for a delayed one-shot"
    );

    // Finite one-shot [10.0 s, 10.2 s): near expiry (10.192 s) -> wake Some(0)
    // until the post-expiry erase frame renders at 10.208 s, then None.
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.target = PresentTime {
        host_ns: start_ns + 192_000_000,
    };
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(1, &[PaletteEntry::from_color(Color::rgb(255, 220, 80))])
        .expect("palette");
    push_backdrop(&mut full, w as f32, h as f32, base);
    push_emitters(
        &mut full,
        1,
        Layer::Overlay,
        0,
        &[sample_ring(
            [48.0, 48.0],
            1,
            EmitterBlend::Over,
            start_ns,
            200,
            RowIndex::ZERO,
        )],
    );
    win.apply(&full);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let idx = composite_and_note(shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("near-expiry draw");
    assert_eq!(win.emitter_wake_ns(true), Some(0));
    assert_eq!(
        win.emitter_wake_ns(false),
        None,
        "a hidden window does zero work, one-shots included (R4-4ab M4)"
    );

    // Even after advancing target past expiry BEFORE render, wake stays Some(0)
    // so the erase frame is guaranteed to run.
    apply_time(&mut win, start_ns + 208_000_000);
    assert_eq!(
        win.emitter_wake_ns(true),
        Some(0),
        "must stay awake until post-expiry erase frame renders"
    );
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert!(win.has_band_work(), "owes one final erase composite");
    assert_eq!(win.emitter_wake_ns(true), None);
    let idx = composite_and_note(shared, &mut win, &target, &onto);
    shared.wait(&idx, READ_BOUND).expect("erase draw");
    assert_eq!(
        differing(&read_drawable(shared, &onto), &target.read_pixels(shared)),
        0,
        "final erase cleared faint near-expiry particles"
    );
}

fn verify_occlusion_and_perceptual_loop_wake_contract(shared: &Arc<DeviceShared>) {
    let (w, h) = (96u32, 96u32);
    let base = Color::rgb(16, 20, 28);
    let start_ns = 10_000_000_000u64;
    let t_loop0 = start_ns + 500_000_000;
    let (mut win, target) = common::window(shared, w, h);

    // Slow breathing looping ring (alpha=64, period=6.0s -> ~93.75 ms step):
    // suppressed when occluded (include_looping = false), advances O(1) on ticks.
    let slow_ring = EmitterRec::ring(RingSpec {
        anchor: [48.0, 48.0],
        from_r: 16.0,
        to_r: 16.0,
        width: [4.0, 4.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 1,
        blend: EmitterBlend::Over,
        start_ns,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .with_alpha(64)
    .looping()
    .with_ambient_period_s(6.0);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.target = PresentTime { host_ns: t_loop0 };
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    full.write_palette(1, &[PaletteEntry::from_color(Color::rgb(255, 220, 80))])
        .expect("palette");
    push_backdrop(&mut full, w as f32, h as f32, base);
    push_emitters(&mut full, 1, Layer::Overlay, 0, &[slow_ring]);
    win.apply(&full);
    win.render(&target);
    let wake0 = win.emitter_wake_ns(true).expect("slow loop wakes");
    let step0 = wake0 - t_loop0;
    assert!(
        (93_000_000..=94_000_000).contains(&step0),
        "slow breathing loop wakes at perceptual step (~93.75 ms), got {step0} ns"
    );
    assert_eq!(
        win.emitter_wake_ns(false),
        None,
        "occluded window suppresses looping emitter wakes"
    );

    // Advance on O(1) fast path: next wake must advance monotonically from t_loop1.
    let t_loop1 = wake0;
    apply_time(&mut win, t_loop1);
    win.render(&target);
    let wake1 = win.emitter_wake_ns(true).expect("slow loop advances");
    assert_eq!(wake1 - t_loop1, step0);

    // Adding a fast ring tightens visible wake to 1.25 ms, still None when occluded.
    let fast_ring = EmitterRec::ring(RingSpec {
        anchor: [48.0, 48.0],
        from_r: 0.0,
        to_r: 100.0,
        width: [4.0, 4.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 1,
        blend: EmitterBlend::Over,
        start_ns,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .looping()
    .with_ambient_period_s(0.5);
    let mut fast_delta = FrameDelta::new();
    fast_delta.target = PresentTime { host_ns: t_loop1 };
    push_emitters(
        &mut fast_delta,
        1,
        Layer::Overlay,
        0,
        &[slow_ring, fast_ring],
    );
    win.apply(&fast_delta);
    assert_eq!(win.emitter_wake_ns(true), Some(t_loop1 + 1_250_000));
    assert_eq!(win.emitter_wake_ns(false), None);
}

fn verify_note_replanned_target_between_render_and_composite(shared: &Arc<DeviceShared>) {
    let (w, h) = (96u32, 96u32);
    let base = Color::rgb(16, 20, 28);
    let start_ns = 4_000_000_000u64;
    let t_initial = start_ns + 20_000_000;
    let t_replanned = start_ns + 140_000_000;

    let make_delta = |host_ns| {
        let mut d = FrameDelta::new();
        d.flags.insert(DeltaFlags::FULL);
        d.target = PresentTime { host_ns };
        d.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
        d.write_palette(1, &[PaletteEntry::from_color(Color::rgb(255, 100, 180))])
            .expect("palette");
        push_backdrop(&mut d, w as f32, h as f32, base);
        push_emitters(
            &mut d,
            1,
            Layer::Overlay,
            0,
            &[sample_ring(
                [48.0, 48.0],
                1,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            )],
        );
        d
    };

    let (mut win_replan, target_r) = common::window(shared, w, h);
    let onto_r = drawable(shared, w, h);
    win_replan.apply(&make_delta(t_initial));
    assert_eq!(win_replan.render(&target_r).outcome, Outcome::Full);
    // Replan target BEFORE composite without a new FrameDelta.
    win_replan.note_replanned_target(PresentTime {
        host_ns: t_replanned,
    });
    let idx_r = composite_and_note(shared, &mut win_replan, &target_r, &onto_r);
    shared.wait(&idx_r, READ_BOUND).expect("replan draw");

    let (mut win_ref, target_ref) = common::window(shared, w, h);
    let onto_ref = drawable(shared, w, h);
    win_ref.apply(&make_delta(t_replanned));
    assert_eq!(win_ref.render(&target_ref).outcome, Outcome::Full);
    let idx_ref = composite_and_note(shared, &mut win_ref, &target_ref, &onto_ref);
    shared.wait(&idx_ref, READ_BOUND).expect("ref draw");

    assert_eq!(
        differing(
            &read_drawable(shared, &onto_r),
            &read_drawable(shared, &onto_ref)
        ),
        0,
        "note_replanned_target between render and composite must match direct target bit-exact"
    );

    // Replan past expiry before composite -> clears band cleanly.
    win_replan.note_replanned_target(PresentTime {
        host_ns: start_ns + 250_000_000,
    });
    assert!(!win_replan.has_band());
    let idx_exp = composite_and_note(shared, &mut win_replan, &target_r, &onto_r);
    shared.wait(&idx_exp, READ_BOUND).expect("replan expiry");
    assert_eq!(
        differing(
            &read_drawable(shared, &onto_r),
            &target_r.read_pixels(shared)
        ),
        0,
        "replanning past expiry clears emitter pixels before composite"
    );
}

fn verify_min_period_clamp_parity(shared: &Arc<DeviceShared>) {
    let (w, h) = (96u32, 96u32);
    let base = Color::rgb(12, 18, 26);
    let bg_px = [base.b, base.g, base.r, 255];
    let start_ns = 6_000_000_000u64;

    // Exact MIN_AMBIENT_PERIOD_S (0.05 s): at age 25 ms (u = 0.5),
    // radius = lerp(4, 24, 0.5) = 14 px (not 4.5 px from a 1.0 s fallback).
    let (mut win_p, target_p) = common::window(shared, w, h);
    let onto_p = drawable(shared, w, h);
    let mut delta_p = FrameDelta::new();
    delta_p.flags.insert(DeltaFlags::FULL);
    delta_p.target = PresentTime {
        host_ns: start_ns + 25_000_000,
    };
    delta_p.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    delta_p
        .write_palette(1, &[PaletteEntry::from_color(Color::rgb(250, 250, 40))])
        .expect("palette");
    push_backdrop(&mut delta_p, w as f32, h as f32, base);
    push_emitters(
        &mut delta_p,
        1,
        Layer::Overlay,
        0,
        &[EmitterRec::ring(RingSpec {
            anchor: [48.0, 48.0],
            from_r: 4.0,
            to_r: 24.0,
            width: [4.0, 4.0],
            ease: EmitterCurve::Linear,
            fade: EmitterCurve::Linear,
            palette_slot: 1,
            blend: EmitterBlend::Over,
            start_ns,
            life_ms: 0,
            row: RowIndex::ZERO,
        })
        .looping()
        .with_ambient_period_s(MIN_AMBIENT_PERIOD_S)],
    );
    win_p.apply(&delta_p);
    win_p.render(&target_p);
    let idx_p = composite_and_note(shared, &mut win_p, &target_p, &onto_p);
    shared.wait(&idx_p, READ_BOUND).expect("0.05s period draw");
    let px_p = read_drawable(shared, &onto_p);
    assert_ne!(
        pixel_at(&px_p, w, 48 + 14, 48),
        bg_px,
        "0.05 s ambient period ring must be at r = 14 px at age = 25 ms"
    );
    assert_eq!(
        pixel_at(&px_p, w, 48 + 4, 48),
        bg_px,
        "0.05 s ambient period must not fall back to 1.0 s (r = 4.5 px)"
    );
}

fn verify_degenerate_emitter_safety(shared: &Arc<DeviceShared>) {
    let (w, h) = (96u32, 96u32);
    let base = Color::rgb(12, 18, 26);
    let start_ns = 6_000_000_000u64;

    // Degenerate emitters: count == 0 burst, zero-width ring, NaN ring ->
    // 0 pixels drawn, 0 wakes requested, no panic.
    let (mut win_z, target_z) = common::window(shared, w, h);
    let onto_z = drawable(shared, w, h);
    let mut delta_z = FrameDelta::new();
    delta_z.flags.insert(DeltaFlags::FULL);
    delta_z.target = PresentTime {
        host_ns: start_ns + 50_000_000,
    };
    delta_z.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    delta_z
        .write_palette(1, &[PaletteEntry::from_color(Color::rgb(255, 255, 255))])
        .expect("palette");
    push_backdrop(&mut delta_z, w as f32, h as f32, base);
    push_emitters(
        &mut delta_z,
        1,
        Layer::Overlay,
        0,
        &[
            EmitterRec::burst(BurstSpec {
                anchor: [48.0, 48.0],
                count: 0,
                speed: [40.0, 80.0],
                cone: [0.0, std::f32::consts::TAU],
                gravity: 0.0,
                drag: 0.0,
                size: [8.0, 8.0],
                fade: EmitterCurve::Linear,
                seed: 1,
                palette_slot: 1,
                blend: EmitterBlend::Over,
                shape: EmitterShape::Disc,
                start_ns,
                life_ms: 200,
                row: RowIndex::ZERO,
            }),
            EmitterRec::ring(RingSpec {
                anchor: [48.0, 48.0],
                from_r: 4.0,
                to_r: 20.0,
                width: [0.0, 0.0],
                ease: EmitterCurve::Linear,
                fade: EmitterCurve::Linear,
                palette_slot: 1,
                blend: EmitterBlend::Over,
                start_ns,
                life_ms: 0,
                row: RowIndex::ZERO,
            })
            .looping(),
            EmitterRec::ring(RingSpec {
                anchor: [f32::NAN, 48.0],
                from_r: f32::NAN,
                to_r: 20.0,
                width: [f32::NAN, f32::NAN],
                ease: EmitterCurve::Linear,
                fade: EmitterCurve::Linear,
                palette_slot: 1,
                blend: EmitterBlend::Over,
                start_ns,
                life_ms: 0,
                row: RowIndex::ZERO,
            })
            .looping(),
            sample_ring(
                [48.0, 48.0],
                1,
                EmitterBlend::Over,
                start_ns,
                0,
                RowIndex::ZERO,
            )
            .looping()
            .with_alpha(0),
        ],
    );
    win_z.apply(&delta_z);
    win_z.render(&target_z);
    assert_eq!(
        win_z.emitter_wake_ns(true),
        None,
        "zero-count / zero-width / NaN / alpha-0 emitters must request zero wakes"
    );
    // R4-4ab M8: an invisible loop is no draw item, so a frame drawn for
    // another reason owes no composite for it.
    assert_eq!(win_z.band_draw_count(), 0, "invisible loops are culled");
    let idx_z = composite_and_note(shared, &mut win_z, &target_z, &onto_z);
    shared.wait(&idx_z, READ_BOUND).expect("degenerate draw");
    assert_eq!(
        differing(
            &read_drawable(shared, &onto_z),
            &target_z.read_pixels(shared)
        ),
        0,
        "degenerate emitters must draw zero pixels"
    );
    let mut other = FrameDelta::new();
    other.target = PresentTime {
        host_ns: start_ns + 66_000_000,
    };
    push_backdrop(&mut other, w as f32, h as f32, Color::rgb(14, 18, 26));
    win_z.apply(&other);
    win_z.render(&target_z);
    assert!(
        !win_z.has_band_work(),
        "a frame drawn for another reason owes no composite for invisible loops"
    );
}

/// R4-4ab M2: a visible burst and ring whose life rounds to 0 ms, without
/// `looping()`, have already expired: no draw item, no wake, no band work,
/// no pixel, before or after their start. The same records made loops draw
/// and wake (the positive control).
fn verify_zero_life_without_loop_bit_has_expired(shared: &Arc<DeviceShared>) {
    let (w, h) = (96u32, 96u32);
    let base = Color::rgb(12, 18, 26);
    let start_ns = 7_000_000_000u64;
    let records = |looped: bool| {
        let burst = sample_burst(
            [32.0, 48.0],
            1,
            EmitterShape::Disc,
            EmitterBlend::Over,
            start_ns,
            0,
            RowIndex::ZERO,
        );
        let ring = sample_ring(
            [64.0, 48.0],
            1,
            EmitterBlend::Over,
            start_ns,
            0,
            RowIndex::ZERO,
        );
        if looped {
            [burst.looping(), ring.looping()]
        } else {
            [burst, ring]
        }
    };
    for looped in [false, true] {
        for planned in [start_ns - 5_000_000, start_ns + 50_000_000] {
            let (mut win, target) = common::window(shared, w, h);
            let onto = drawable(shared, w, h);
            let mut delta = FrameDelta::new();
            delta.flags.insert(DeltaFlags::FULL);
            delta.target = PresentTime { host_ns: planned };
            delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
            delta
                .write_palette(1, &[PaletteEntry::from_color(Color::rgb(255, 255, 255))])
                .expect("palette");
            push_backdrop(&mut delta, w as f32, h as f32, base);
            push_emitters(&mut delta, 1, Layer::Overlay, 0, &records(looped));
            win.apply(&delta);
            win.render(&target);
            let drawing = looped && planned >= start_ns;
            let wake = win.emitter_wake_ns(true);
            if !looped {
                assert_eq!(wake, None, "a zero life wakes nothing (planned {planned})");
                assert_eq!(win.band_draw_count(), 0, "a zero life is no draw item");
                assert!(!win.has_band(), "a zero life is no band");
            } else if drawing {
                assert!(wake.is_some_and(|t| t > planned), "a loop wakes: {wake:?}");
                assert_eq!(win.band_draw_count(), 2, "both loops draw");
            } else {
                assert_eq!(wake, Some(start_ns), "a delayed loop wakes at its start");
            }
            let idx = composite_and_note(shared, &mut win, &target, &onto);
            shared.wait(&idx, READ_BOUND).expect("zero-life draw");
            let changed = differing(&read_drawable(shared, &onto), &target.read_pixels(shared));
            if drawing {
                assert!(
                    changed > 50,
                    "positive control: the loops drew ({changed} px)"
                );
            } else {
                assert_eq!(
                    changed, 0,
                    "nothing drew (looped {looped}, planned {planned})"
                );
            }
        }
    }
}

/// R4-4ab M4: the emitter clock is each delta's planned present time. A host
/// that applies a delta with `target.host_ns == 0` while emitters live has
/// not wired it, and a debug build says so at once.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "planned present time")]
fn a_delta_without_a_planned_time_panics_while_emitters_live() {
    let shared = common::shared();
    let (w, h) = (64u32, 64u32);
    let (mut win, target) = common::window(&shared, w, h);
    let mut full = FrameDelta::new();
    full.flags.insert(DeltaFlags::FULL);
    full.target = PresentTime {
        host_ns: 1_000_000_000,
    };
    full.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    push_backdrop(&mut full, w as f32, h as f32, Color::rgb(10, 10, 10));
    push_emitters(
        &mut full,
        1,
        Layer::Overlay,
        0,
        &[sample_ring(
            [32.0, 32.0],
            1,
            EmitterBlend::Over,
            1_000_000_000,
            200,
            RowIndex::ZERO,
        )],
    );
    win.apply(&full);
    win.render(&target);
    // The next frame forgets its planned time.
    win.apply(&FrameDelta::new());
}

/// How far `dimmed` is from `plain` dimmed to `keep` (each colour channel
/// scaled in linear light), at worst, outside `modal` and `ring` (the
/// under part), and how far it is from `plain` inside `modal` and from the
/// dimmed picture inside `ring`.
fn dim_offsets(
    plain: &[u8],
    dimmed: &[u8],
    px: u32,
    keep: f32,
    modal: [u32; 4],
    ring: [u32; 4],
) -> (u8, u8, u8) {
    let inside =
        |[x0, y0, x1, y1]: [u32; 4], x: u32, y: u32| (x0..x1).contains(&x) && (y0..y1).contains(&y);
    let (mut under, mut over, mut ringed) = (0u8, 0u8, 0u8);
    for y in 0..px {
        for x in 0..px {
            let (was, now) = (pixel_at(plain, px, x, y), pixel_at(dimmed, px, x, y));
            let want = [
                linear_to_srgb_u8(srgb_u8_to_linear(was[0]) * keep),
                linear_to_srgb_u8(srgb_u8_to_linear(was[1]) * keep),
                linear_to_srgb_u8(srgb_u8_to_linear(was[2]) * keep),
                was[3],
            ];
            let off_dimmed = (0..4).map(|c| want[c].abs_diff(now[c])).max().unwrap_or(0);
            if inside(modal, x, y) {
                over = over.max((0..4).map(|c| was[c].abs_diff(now[c])).max().unwrap_or(0));
            } else if inside(ring, x, y) {
                // Undimmed over the dimmed base: brighter than the dimmed
                // picture where the ring draws.
                ringed = ringed.max(off_dimmed);
            } else {
                under = under.max(off_dimmed);
            }
        }
    }
    (under, over, ringed)
}

/// A modal's dim (C-dim, flow 15) covers the emitters under the modal as
/// it covers the base: outside the modal's quad every pixel is the
/// undimmed composite's at `1 - dim` of its linear colour (an `Over` burst
/// and an `Add` ring, drawn with the emitter's dimmed pipeline); the
/// modal's quad, drawn after them, is as it was. The modal's first segment
/// is an emitter, drawn straight after the dimmed ones with no quad
/// between (so only the emitter's own pipeline key tells the two apart):
/// it is drawn undimmed, over the dimmed base.
#[test]
fn a_modal_dim_covers_the_emitters_under_it() {
    let shared = common::shared();
    let px = 128u32;
    let base = Color::rgb(60, 80, 100);
    let start_ns = 1_000_000_000u64;
    let eval_ns = start_ns + 100_000_000;
    let mut win = WindowRenderer::new(&shared, common::small_config());
    let target = RetainedTarget::new(&shared, px, px);
    let onto = drawable(&shared, px, px);
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    delta
        .write_palette(
            1,
            &[
                PaletteEntry::from_color(Color::rgb(245, 30, 30)),
                // Dark enough that the Add ring never clamps (DIMMED_BLEND's
                // limit): checked below.
                PaletteEntry::from_color(Color::rgb(20, 110, 130)),
            ],
        )
        .expect("palette write");
    push_backdrop(&mut delta, px as f32, px as f32, base);
    push_emitters(
        &mut delta,
        1,
        Layer::Overlay,
        10,
        &[
            sample_burst(
                [32.0, 32.0],
                1,
                EmitterShape::Disc,
                EmitterBlend::Over,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
            sample_ring(
                [96.0, 32.0],
                2,
                EmitterBlend::Add,
                start_ns,
                200,
                RowIndex::ZERO,
            ),
        ],
    );
    // The modal's first segment: a ring left of its quad.
    let ring_box = [0u32, 80, 40, 120];
    push_emitters(
        &mut delta,
        2,
        Layer::Overlay,
        20,
        &[sample_ring(
            [20.0, 100.0],
            1,
            EmitterBlend::Over,
            start_ns,
            200,
            RowIndex::ZERO,
        )],
    );
    let modal = [40u32, 80, 104, 120];
    let mut seg = delta.begin_segment(header(3, Layer::Overlay, 21));
    seg.push(&[QuadRec::new(
        modal.map(|edge| edge as f32),
        Paint::Literal(Color::rgb(230, 230, 210)),
        RowIndex::ZERO,
    )
    .with_common_flags(flags::SNAP)]);
    seg.finish();
    delta.target = PresentTime { host_ns: eval_ns };
    win.apply(&delta);
    assert_eq!(win.render(&target).outcome, Outcome::Full);
    let index = composite_and_note(&shared, &mut win, &target, &onto);
    shared
        .wait(&index, READ_BOUND)
        .expect("composite completes");
    let plain = read_drawable(&shared, &onto);
    let lit = count_changed_in_rect(&plain, px, base, 0, 0, px, 72);
    assert!(lit > 100, "the emitters drew ({lit} pixels)");
    let [r0, r1, r2, r3] = ring_box;
    let ring_lit = count_changed_in_rect(&plain, px, base, r0, r1, r2, r3);
    assert!(ring_lit > 50, "the modal's ring drew ({ring_lit} pixels)");
    assert!(
        plain.chunks(4).all(|p| p[..3].iter().all(|&c| c < 255)),
        "nothing clamps in the undimmed picture"
    );

    let mut dim = FrameDelta::new();
    dim.target = PresentTime { host_ns: eval_ns };
    dim.set_base_dim(0.4, Some(seg_id(2)));
    win.apply(&dim);
    assert_eq!(win.render(&target).outcome, Outcome::IdenticalComposite);
    assert!(win.has_band_work(), "a dim change owes a composite");
    let index = composite_and_note(&shared, &mut win, &target, &onto);
    shared
        .wait(&index, READ_BOUND)
        .expect("composite completes");
    let dimmed = read_drawable(&shared, &onto);

    let (under, over, ring) = dim_offsets(&plain, &dimmed, px, 0.6, modal, ring_box);
    println!(
        "emitters under a 0.4 dim: worst {under} levels off; the modal {over}; the modal's \
         ring {ring} off the dimmed picture"
    );
    assert!(
        ring >= 8,
        "the modal's ring is undimmed: only {ring} levels off the dimmed picture"
    );
    // Each particle's blend rounds to 8 bits on both sides.
    assert!(
        under <= 3,
        "under the modal: {under} levels off the dimmed picture"
    );
    assert_eq!(over, 0, "the modal is undimmed");
}
