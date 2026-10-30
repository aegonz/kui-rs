//! Regression: a partial repaint with OVERLAPPING damage rects must be
//! pixel-identical to a full repaint.
//!
//! `UnifiedRenderer::fill_main_pass` dispatches every batch once per
//! damage scissor (`run_for_scissors`), and `DamageRegion` deliberately
//! keeps perpendicular overlapping rects separate (see
//! `COALESCE_MAX_WASTE` — the "chart crosshair" case). Before the fix,
//! a translucent primitive lying in the intersection of two damage
//! rects was alpha-composited once per rect — visible as nested
//! rectangular bands at the scissor edges. That was the mechanism
//! behind client-app's "forming candle wrapped in nested translucent
//! stripes" report: the swell's low-alpha Gaussian halo crosses the
//! last-price row / crosshair damage strips on every animated frame.
//!
//! `compute_damage_scissors` now decomposes the damage set into
//! pixel-disjoint scissors before dispatch, so each pixel is drawn at
//! most once per batch. The first two tests render the same primitive
//! stream into one retained texture — frame 1 full (damage `None`), then
//! partial frames with overlapping damage rects — and assert the
//! partial frames match the full-render baseline EXACTLY, and that the
//! blur halo's fringe stays a smooth ramp with no discrete steps at the
//! scissor edges.
//!
//! The second test runs the *production* forming-candle swell
//! parameters (client-app `forming_candle_swell.rs`: blur radius 14,
//! halo alpha 35 = theme glow 70 × HALO_ALPHA_SCALE 0.5, source
//! outset 2 × 1, corner radius 3) at Retina `scale_factor` 2.0.
//!
//! The last two pin GPU-12 (`framework-audit-2026-09-rendering.md:109-115`),
//! where the damage scissors are DISJOINT: a backdrop blur copies, blurs
//! and composites its whole source rect once per scissor, so a later
//! scissor samples what an earlier one already composited. Under one
//! scissor the backdrop matches a full render (a guard); cut into 2 or 4
//! scissors it does not, and that row asserts the defect, against the
//! full render and the CPU oracle, until A23 fixes it.

#![cfg(feature = "pixels")]

use std::sync::{Arc, Mutex};

use kui::layout::{CornerRadii, Rect, Size};
use kui::render::{
    BackdropBlurPrimitive, Primitive, RectPrimitive, ShaderRegistry, UnifiedRenderer,
};
use kui::style::Color;
use kui::text::TextSystem;
use kui_test::golden_corpus::oracle_renderer;
use kui_test::oracle::OracleTolerance;

/// Dark opaque background, like the chart pane.
const BG: Color = Color::rgb(13, 17, 23);
/// Translucent red, like the swell halo at peak (theme glow alpha 70 ×
/// `HALO_ALPHA_SCALE` 0.5).
const HALO: Color = Color::rgba(255, 123, 114, 35);
/// Opaque bearish body fill, as the swell's body re-fill paints it.
const BODY: Color = Color::rgb(248, 81, 73);

/// Production swell constants (client-app `forming_candle_swell.rs`).
const HALO_BLUR: f32 = 14.0;
const HALO_SOURCE_PADDING_X: f32 = 2.0;
const HALO_SOURCE_PADDING_Y: f32 = 1.0;
const HALO_SOURCE_CORNER_RADIUS: f32 = 3.0;

struct Gpu {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    renderer: UnifiedRenderer,
}

fn gpu() -> Gpu {
    let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    instance_descriptor.backends = wgpu::Backends::all();
    let instance = wgpu::Instance::new(instance_descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: true,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .or_else(|_| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
    })
    .expect("no wgpu adapter available");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("partial-damage repro device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_webgl2_defaults(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .expect("wgpu device acquisition failed");
    let device = Arc::new(device);
    let queue = Arc::new(queue);
    let renderer = UnifiedRenderer::new(
        Arc::clone(&device),
        Arc::clone(&queue),
        wgpu::TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &ShaderRegistry::new(),
        kui::graphics::GpuErrorCount::default(),
    );
    Gpu {
        device,
        queue,
        renderer,
    }
}

/// A retained render target: one texture reused across frames so a
/// partial repaint composites over the previous frame's contents, the
/// way the swap chain does.
struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
}

impl Target {
    fn new(gpu: &Gpu, width: u32, height: u32) -> Self {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("repro target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture,
            view,
            width,
            height,
        }
    }

    /// The renderer's viewport is in PHYSICAL pixels (see
    /// `kui_test::GpuRenderer::render_to_image_with_timing`), and so are
    /// damage rects.
    fn viewport(&self) -> Size {
        Size::new(self.width as f32, self.height as f32)
    }
}

/// One frame's pixels, tightly packed RGBA.
struct Frame {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

impl Frame {
    fn px(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }

    /// Red channel along one scanline — the halo fringe profile.
    fn red_row(&self, y: u32) -> Vec<u8> {
        (0..self.width).map(|x| self.px(x, y)[0]).collect()
    }
}

/// Render `primitives` into `target`, optionally clearing first and
/// optionally restricting the repaint to `damage`. Returns the pixels.
fn render_frame(
    gpu: &mut Gpu,
    target: &Target,
    primitives: &[Primitive],
    scale_factor: f32,
    damage: Option<&[Rect]>,
    clear: bool,
) -> Frame {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("repro frame"),
        });
    if clear {
        let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    gpu.renderer.render(
        &mut encoder,
        &target.view,
        &target.texture,
        primitives,
        target.viewport(),
        scale_factor,
        damage,
        &[],
    );
    gpu.queue.submit([encoder.finish()]);
    gpu.renderer.finalize_frame();
    readback(gpu, target)
}

fn readback(gpu: &Gpu, target: &Target) -> Frame {
    let (w, h) = (target.width, target.height);
    let bytes_per_row =
        (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("repro staging"),
        size: u64::from(bytes_per_row) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("repro readback"),
        });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = staging.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("device poll");
    let mapped = slice.get_mapped_range().expect("mapped range");
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for row in 0..h {
        let start = (row * bytes_per_row) as usize;
        data.extend_from_slice(&mapped[start..start + (w * 4) as usize]);
    }
    Frame {
        data,
        width: w,
        height: h,
    }
}

/// Assert `partial` is byte-identical to `baseline`, reporting the
/// worst-drifting pixel when it is not.
fn assert_matches_baseline(baseline: &Frame, partial: &Frame, label: &str) {
    let mut worst_delta = 0_i32;
    let mut worst = String::new();
    let mut differing = 0_usize;
    for y in 0..baseline.height {
        for x in 0..baseline.width {
            let a = baseline.px(x, y);
            let b = partial.px(x, y);
            if a == b {
                continue;
            }
            differing += 1;
            let delta = a
                .iter()
                .zip(b.iter())
                .map(|(p, q)| (i32::from(*p) - i32::from(*q)).abs())
                .max()
                .unwrap_or(0);
            if delta > worst_delta {
                worst_delta = delta;
                worst = format!("({x}, {y}): baseline {a:?} -> partial {b:?} (Δ{delta})");
            }
        }
    }
    assert!(
        differing == 0,
        "{label}: partial repaint diverged from the full-render baseline \
         at {differing} px — worst {worst}.",
    );
}

/// Largest absolute per-pixel step in `profile[x0..x1]`, with its x.
fn max_step(profile: &[u8], x0: usize, x1: usize) -> (i32, usize) {
    (x0 + 1..x1).fold((0_i32, x0), |(best, at), x| {
        let step = (i32::from(profile[x]) - i32::from(profile[x - 1])).abs();
        if step > best { (step, x) } else { (best, at) }
    })
}

// ---------------------------------------------------------------
// 1× scenario: a flat translucent rect and a blur-group halo under
// crossing damage strips.
// ---------------------------------------------------------------

const W: u32 = 200;
const H: u32 = 150;

/// Opaque background + one translucent flat rect + one blur-group halo
/// (the exact shape `draw_shadow` with `blur >= 1` synthesizes).
fn scene() -> Vec<Primitive> {
    let flat = Rect::from_xywh(90.0, 20.0, 20.0, 110.0);
    let halo_src = Rect::from_xywh(30.0, 15.0, 30.0, 120.0);
    vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, W as f32, H as f32), BG),
        Primitive::filled_rect(flat, HALO),
        Primitive::blur_group(vec![Primitive::filled_rect(halo_src, HALO)], HALO_BLUR),
    ]
}

#[test]
fn overlapping_damage_scissors_double_composite_translucent_content() {
    let mut gpu = gpu();
    let target = Target::new(&gpu, W, H);
    let primitives = scene();

    // Frame 1: full render (damage None) over a cleared target.
    let baseline = render_frame(&mut gpu, &target, &primitives, 1.0, None, true);

    // Frame 2: identical primitives, retained framebuffer (no clear),
    // partial repaint with two OVERLAPPING damage rects — a tall band
    // over the translucent shapes and a wide strip crossing both (the
    // crosshair / last-price-row shape `DamageRegion` refuses to
    // coalesce by design).
    let tall = Rect::from_xywh(20.0, 0.0, 100.0, H as f32);
    let strip = Rect::from_xywh(0.0, 60.0, W as f32, 12.0);
    let partial = render_frame(
        &mut gpu,
        &target,
        &primitives,
        1.0,
        Some(&[tall, strip]),
        false,
    );

    // Probe points (y = 66 lies inside the strip):
    //   flat rect:   x 90..110  → in tall ∩ strip at (100, 66)
    //   blur halo:   x 30..60   → in tall ∩ strip at (45, 66)
    println!(
        "flat overlap: baseline {:?} -> partial {:?}",
        baseline.px(100, 66),
        partial.px(100, 66)
    );
    println!(
        "halo overlap: baseline {:?} -> partial {:?}",
        baseline.px(45, 66),
        partial.px(45, 66)
    );

    // Every pixel — inside one scissor, inside both, or outside the
    // damage set entirely — must equal the full-render baseline. With
    // pixel-disjoint scissors each batch touches every pixel at most
    // once, so partial repaint is idempotent.
    assert_matches_baseline(&baseline, &partial, "two overlapping damage rects");

    // Frame 3: three mutually overlapping rects (tall band + wide strip
    // + a small rect nested inside both) — a harder case for the band
    // decomposition.
    let nested = Rect::from_xywh(80.0, 55.0, 40.0, 30.0);
    let partial3 = render_frame(
        &mut gpu,
        &target,
        &primitives,
        1.0,
        Some(&[tall, strip, nested]),
        false,
    );
    assert_matches_baseline(&baseline, &partial3, "three overlapping damage rects");

    // Direct read of the user-visible symptom: scan the halo's fringe
    // on a row inside the overlap band. A double-composited scissor
    // edge shows up as an abrupt step in the middle of the Gaussian
    // ramp; a correct fringe steps by at most a few levels per pixel.
    let profile = partial3.red_row(66);
    println!("halo fringe (red, y=66): {profile:?}");
    // The flat translucent rect at x 90..110 has genuine hard edges, so
    // bound the step over the blur halo's fringe only (x < 80). The 1×
    // Gaussian ramp itself steps by up to 8 levels/px here; a
    // double-composited scissor edge stepped by ~34 (105 → 139), so 12
    // separates "smooth ramp" from "banding" with margin on both sides.
    let (halo_step, halo_at) = max_step(&profile, 0, 80);
    println!("halo-only max per-pixel step {halo_step} at x={halo_at}");
    assert!(
        halo_step <= 12,
        "blur halo fringe must stay a smooth ramp across the damage \
         scissor edges; max per-pixel step {halo_step} at x={halo_at} \
         in {profile:?}",
    );
}

// ---------------------------------------------------------------
// Retina scenario at the production swell parameters.
// ---------------------------------------------------------------

/// Logical viewport for the swell scene; physical is 2×.
const SWELL_W: f32 = 200.0;
const SWELL_H: f32 = 150.0;
const SWELL_SCALE: f32 = 2.0;

/// The forming candle's body, in logical px — a thin bar on the right
/// of the pane, as `render_forming_candle_swell` computes it from the
/// viewport's candle body width.
fn swell_body() -> Rect {
    Rect::from_xywh(146.5, 40.0, 7.0, 70.0)
}

/// The real swell primitive stream: the historical body, the halo
/// (`draw_shadow` with `blur >= 1` → a one-rect blur group over the
/// body rect outset by the production paddings, corner radius 3), and
/// the body re-fill on top.
fn swell_scene() -> Vec<Primitive> {
    let body = swell_body();
    let halo_source = Rect::from_xywh(
        body.origin.x - HALO_SOURCE_PADDING_X,
        body.origin.y - HALO_SOURCE_PADDING_Y,
        body.size.width + 2.0 * HALO_SOURCE_PADDING_X,
        body.size.height + 2.0 * HALO_SOURCE_PADDING_Y,
    );
    vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, SWELL_W, SWELL_H), BG),
        Primitive::filled_rect(body, BODY),
        Primitive::blur_group(
            vec![Primitive::Rect(
                RectPrimitive::new(halo_source)
                    .fill(HALO)
                    .corner_radii(CornerRadii::all(HALO_SOURCE_CORNER_RADIUS)),
            )],
            HALO_BLUR,
        ),
        Primitive::filled_rect(body, BODY),
    ]
}

/// Damage rects in PHYSICAL px, shaped like the live chart's: the
/// halo's own output rect (the blur group's bounds, which
/// `expand_effect_dependencies` re-damages every animated frame), the
/// full-width last-price row crossing it, and the body change rect
/// nested inside the halo band.
fn swell_damage() -> [Rect; 3] {
    let body = swell_body();
    let halo_output = Rect::from_xywh(
        (body.origin.x - HALO_SOURCE_PADDING_X - HALO_BLUR) * SWELL_SCALE,
        (body.origin.y - HALO_SOURCE_PADDING_Y - HALO_BLUR) * SWELL_SCALE,
        (body.size.width + 2.0 * (HALO_SOURCE_PADDING_X + HALO_BLUR)) * SWELL_SCALE,
        (body.size.height + 2.0 * (HALO_SOURCE_PADDING_Y + HALO_BLUR)) * SWELL_SCALE,
    );
    let last_price_row = Rect::from_xywh(0.0, 70.0 * SWELL_SCALE, SWELL_W * SWELL_SCALE, 8.0);
    let body_rect = Rect::from_xywh(
        body.origin.x * SWELL_SCALE,
        body.origin.y * SWELL_SCALE,
        body.size.width * SWELL_SCALE,
        body.size.height * SWELL_SCALE,
    );
    [halo_output, last_price_row, body_rect]
}

#[test]
fn production_swell_halo_survives_overlapping_damage_at_retina_scale() {
    let mut gpu = gpu();
    let target = Target::new(
        &gpu,
        (SWELL_W * SWELL_SCALE) as u32,
        (SWELL_H * SWELL_SCALE) as u32,
    );
    let primitives = swell_scene();

    let baseline = render_frame(&mut gpu, &target, &primitives, SWELL_SCALE, None, true);
    let damage = swell_damage();
    let partial = render_frame(
        &mut gpu,
        &target,
        &primitives,
        SWELL_SCALE,
        Some(&damage),
        false,
    );

    assert_matches_baseline(
        &baseline,
        &partial,
        "production swell @2× under 3 damage rects",
    );

    // The fringe on a row inside the last-price band — the row the user
    // sees the nested stripes on. Sample left of the body only, so the
    // body's own hard edge is excluded.
    let row = (70.0 * SWELL_SCALE) as u32 + 2;
    let profile = partial.red_row(row);
    let body_left = (swell_body().origin.x * SWELL_SCALE) as usize;
    println!(
        "swell fringe (red, y={row}, x 0..{body_left}): {:?}",
        &profile[..body_left]
    );
    let (step, at) = max_step(&profile, 0, body_left);
    println!("swell fringe max per-pixel step {step} at x={at}");
    // At 2× the production Gaussian ramps by ≤ 4 levels/px (measured in
    // client-app's `tests/swell_halo_banding_repro.rs` control); a
    // double-composited scissor edge steps by tens of levels.
    assert!(
        step <= 6,
        "production swell halo must read as one smooth bloom across the \
         damage scissor edges; max per-pixel step {step} at x={at} in \
         {:?}",
        &profile[..body_left],
    );
    // …and the fringe must actually be a fringe: a visible ramp from
    // background to the halo peak, not a flat field (a guard against
    // the assertions above passing vacuously on an empty row).
    let peak = profile[..body_left].iter().copied().max().unwrap_or(0);
    assert!(
        peak >= BG.r + 8,
        "expected a visible halo fringe left of the body, peak red {peak}",
    );
}

// ---------------------------------------------------------------
// GPU-12: one backdrop blur under disjoint damage scissors.
// ---------------------------------------------------------------

/// Logical viewport of the GPU-12 scene; the target is this times `scale`.
const GPU12_W: f32 = 400.0;
const GPU12_H: f32 = 300.0;
/// Backdrop blur radius, logical px (the renderer multiplies by `scale`).
const GPU12_RADIUS: f32 = 8.0;
/// Both GPU-12 rows run at 1× and at Retina 2×.
const GPU12_SCALES: [f32; 2] = [1.0, 2.0];

/// Whether kui's frames are held to the CPU oracle here. Its tolerances
/// are calibrated on Metal frames, so, as in `pixel_oracle.rs`, only
/// macOS compares them; elsewhere the rows compare frame against frame.
const ORACLE_JUDGES_FRAMES: bool = cfg!(target_os = "macos");

/// One black and white edge at x = 200 (the backdrop's middle column),
/// under a backdrop blur over logical (100, 100, 200, 100).
fn gpu12_backdrop_scene() -> Vec<Primitive> {
    vec![
        Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, GPU12_W / 2.0, GPU12_H),
            Color::BLACK,
        ),
        Primitive::filled_rect(
            Rect::from_xywh(GPU12_W / 2.0, 0.0, GPU12_W / 2.0, GPU12_H),
            Color::WHITE,
        ),
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(100.0, 100.0, 200.0, 100.0),
            CornerRadii::ZERO,
            GPU12_RADIUS,
        )),
    ]
}

/// The GPU-12 scene's retained target at `scale`, in PHYSICAL px.
fn gpu12_target(gpu: &Gpu, scale: f32) -> Target {
    Target::new(gpu, (GPU12_W * scale) as u32, (GPU12_H * scale) as u32)
}

/// The backdrop job's PHYSICAL source rect (left, top, right, bottom):
/// the dest outset by `ceil(radius * scale)`, as
/// `tessellate_backdrop_blur` pads it.
fn gpu12_source_rect(scale: f32) -> [f32; 4] {
    let pad = (GPU12_RADIUS * scale).ceil();
    [
        100.0 * scale - pad,
        100.0 * scale - pad,
        300.0 * scale + pad,
        200.0 * scale + pad,
    ]
}

/// Damage in PHYSICAL px: the source rect whole, cut at its middle column,
/// or cut at its middle column and row (top-left, top-right, bottom-left,
/// bottom-right). The pieces abut, cover the backdrop's whole sample
/// region, and stay under `compute_damage_scissors`' collapse limits, so
/// the renderer keeps each piece as a scissor, in this order.
fn gpu12_damage(scale: f32, pieces: u32) -> Vec<Rect> {
    let [l, t, r, b] = gpu12_source_rect(scale);
    let (mx, my) = ((l + r) / 2.0, (t + b) / 2.0);
    let ltrb = |l: f32, t: f32, r: f32, b: f32| Rect::from_xywh(l, t, r - l, b - t);
    match pieces {
        1 => vec![ltrb(l, t, r, b)],
        2 => vec![ltrb(l, t, mx, b), ltrb(mx, t, r, b)],
        4 => vec![
            ltrb(l, t, mx, my),
            ltrb(mx, t, r, my),
            ltrb(l, my, mx, b),
            ltrb(mx, my, r, b),
        ],
        _ => unreachable!("1, 2 or 4 pieces"),
    }
}

/// The readback as an `RgbaImage` for `OracleFrame::compare`.
fn to_rgba(frame: &Frame) -> image::RgbaImage {
    image::RgbaImage::from_raw(frame.width, frame.height, frame.data.clone())
        .expect("readback is tightly packed RGBA")
}

/// How many pixels inside `rect` (PHYSICAL px, whole-pixel edges, cut to
/// the frame) differ between the two frames.
fn differing_pixels(baseline: &Frame, partial: &Frame, rect: Rect) -> usize {
    let (x0, x1) = (
        rect.left() as u32,
        (rect.right() as u32).min(baseline.width),
    );
    let (y0, y1) = (
        rect.top() as u32,
        (rect.bottom() as u32).min(baseline.height),
    );
    (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .filter(|&(x, y)| baseline.px(x, y) != partial.px(x, y))
        .count()
}

/// A backdrop blur under one damage scissor that covers its whole sample
/// region matches a full render exactly: the frame repaints everything
/// the backdrop's copy reads before the copy runs. The GPU-12 row below
/// cuts the same region into 2 and 4 scissors.
#[test]
fn a_backdrop_blur_under_one_scissor_matches_a_full_render() {
    let mut gpu = gpu();
    let scene = gpu12_backdrop_scene();
    for scale in GPU12_SCALES {
        let target = gpu12_target(&gpu, scale);
        let baseline = render_frame(&mut gpu, &target, &scene, scale, None, true);
        let copies_before = gpu.renderer.render_work().effect_copies;
        let damage = gpu12_damage(scale, 1);
        let partial = render_frame(&mut gpu, &target, &scene, scale, Some(&damage), false);
        // The retained target still holds the baseline, so a damaged frame
        // that drew nothing would match it too: the backdrop must have been
        // sampled again.
        let copies = gpu.renderer.render_work().effect_copies - copies_before;
        assert_eq!(
            copies, 1,
            "GPU-12 backdrop @{scale}x: the damaged frame must copy the backdrop once, \
             or matching the baseline proves nothing",
        );
        assert_matches_baseline(
            &baseline,
            &partial,
            &format!("GPU-12 backdrop @{scale}x under one scissor"),
        );
    }
}

/// GPU-12 (`framework-audit-2026-09-rendering.md:109-115`), as the user
/// sees it: a backdrop blur runs its framebuffer copy, its two blur passes
/// and its composite once per damage scissor, each time over its whole
/// source rect, so a later scissor's copy samples pixels an earlier
/// scissor already composited. Here the cut runs down the black and white
/// edge: scissor 2 blurs scissor 1's already blurred edge a second time,
/// so its pixels near the seam differ from a full render, and the CPU
/// oracle rejects the frame.
///
/// The row asserts the defect on purpose: it passes while GPU-12
/// reproduces. A23 fixes it (pixels match a full render whatever the
/// scissor order), and the row then fails, saying to flip it to the
/// one-scissor guard's expectation and clear GPU-12.
#[test]
fn known_defect_gpu12_a_backdrop_blur_across_disjoint_scissors_differs_from_a_full_render() {
    let mut gpu = gpu();
    let scene = gpu12_backdrop_scene();
    let oracle = oracle_renderer();
    for scale in GPU12_SCALES {
        let target = gpu12_target(&gpu, scale);
        let expected = oracle
            .render(&scene, Size::new(GPU12_W, GPU12_H), scale)
            .expect("the oracle draws the GPU-12 scene");
        for pieces in [2, 4] {
            let case = format!("GPU-12 backdrop @{scale}x under {pieces} scissors");
            let baseline = render_frame(&mut gpu, &target, &scene, scale, None, true);
            if ORACLE_JUDGES_FRAMES {
                let report = expected.compare(&to_rgba(&baseline), OracleTolerance::BLUR);
                assert!(
                    report.passed,
                    "{case}: the full render fails the oracle at `OracleTolerance::BLUR`, so \
                     this row cannot tell GPU-12 from a blur the oracle does not accept. Do not \
                     widen the tolerance here: {report}",
                );
            }
            let damage = gpu12_damage(scale, pieces);
            let partial = render_frame(&mut gpu, &target, &scene, scale, Some(&damage), false);
            let in_scissor_2 = differing_pixels(&baseline, &partial, damage[1]);
            let whole = Rect::from_xywh(0.0, 0.0, partial.width as f32, partial.height as f32);
            match (in_scissor_2, differing_pixels(&baseline, &partial, whole)) {
                (0, 0) => panic!(
                    "GPU-12 no longer reproduces: disjoint scissors over one backdrop now match \
                     a full render. Flip this row and clear GPU-12 (A23). ({case})"
                ),
                (0, elsewhere) => panic!(
                    "{case}: scissor 2 matches the full render but {elsewhere} px elsewhere do \
                     not. GPU-12 changed shape: read the frames before flipping this row."
                ),
                _ => {}
            }
            if ORACLE_JUDGES_FRAMES {
                let report = expected.compare(&to_rgba(&partial), OracleTolerance::BLUR);
                assert!(
                    !report.passed,
                    "{case}: {in_scissor_2} px in scissor 2 differ from the full render, yet \
                     the frame passes the oracle at `OracleTolerance::BLUR`, which therefore \
                     hides GPU-12: {report}",
                );
            }
        }
    }
}
