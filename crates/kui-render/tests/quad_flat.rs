//! Snapped quads without radii (drawn with hard edges) against tiny-skia,
//! and the routes that must land the same bytes. Needs the Metal adapter;
//! never skipped.

mod common;

use common::{Mirror, differing, root_row};
use kui_records::{Paint, PaletteEntry, QuadRec, RowIndex, flags};
use kui_render::{
    DeviceOptions, DeviceShared, NoAdapter, UploadRoute, WindowConfig, WindowRenderer,
};
use kui_types::Color;
use resvg::tiny_skia;

const WIDTH: u32 = 96;
const HEIGHT: u32 = 72;
const DX: f32 = 3.25;
const DY: f32 = -1.75;

const PALETTE: [Color; 4] = [
    Color::rgb(0, 0, 0),
    Color::rgb(30, 90, 200),
    Color::rgb(250, 200, 10),
    Color::rgb(128, 128, 128),
];

/// Overlapping snapped quads with fractional edges, palette and literal
/// fills, partly off the target.
fn scene(scale: f32) -> (Mirror, Vec<([f32; 4], Color)>) {
    let quads = [
        (
            [0.0, 0.0, 40.0, 30.0],
            Paint::Literal(Color::rgb(200, 30, 40)),
        ),
        ([5.3, 4.6, 17.8, 12.2], Paint::slot(1)),
        (
            [10.6, 8.1, 30.3, 20.9],
            Paint::Literal(Color::rgb(20, 160, 90)),
        ),
        ([-3.0, 18.2, 12.1, 40.0], Paint::slot(2)),
        ([24.9, 2.1, 25.3, 9.3], Paint::slot(3)),
        (
            [33.7, 25.9, 60.2, 50.6],
            Paint::Literal(Color::rgb(1, 2, 3)),
        ),
    ];
    let records: Vec<QuadRec> = quads
        .iter()
        .map(|&(rect, fill)| {
            QuadRec::new(rect, fill, RowIndex::ZERO).with_common_flags(flags::SNAP)
        })
        .collect();
    let mirror = Mirror {
        // Two segments, keyed in reverse of their index: key order is
        // painter's order.
        segments: vec![records[3..].to_vec(), records[..3].to_vec()],
        keys: vec![20, 10],
        palette: PALETTE.map(PaletteEntry::from_color).to_vec(),
        root: root_row(scale, DX, DY),
    };
    let color = |paint: Paint| match paint {
        Paint::Literal(color) => color,
        Paint::Palette { slot, .. } => PALETTE[slot as usize],
    };
    let expected = quads
        .iter()
        .map(|&(rect, fill)| (rect, color(fill)))
        .collect();
    (mirror, expected)
}

/// The snapped device edge of local coordinate `v`, checked to lie away
/// from a rounding tie so that GPU and CPU arithmetic agree.
fn snap(v: f32, scale: f32, shift: f32) -> f32 {
    let device = f64::from(v) * f64::from(scale) + f64::from(shift);
    let fraction = device - device.floor();
    assert!(
        (fraction - 0.5).abs() > 1e-3,
        "edge {device} is too near a tie"
    );
    (device + 0.5).floor() as f32
}

/// tiny-skia's picture of the scene: each quad's snapped rect, no
/// anti-aliasing, painter's order, on a transparent target.
fn oracle(scale: f32, quads: &[([f32; 4], Color)]) -> Vec<u8> {
    let mut pixmap = tiny_skia::Pixmap::new(WIDTH, HEIGHT).expect("pixmap");
    for &([x0, y0, x1, y1], color) in quads {
        let rect = tiny_skia::Rect::from_ltrb(
            snap(x0, scale, DX),
            snap(y0, scale, DY),
            snap(x1, scale, DX),
            snap(y1, scale, DY),
        );
        let Some(rect) = rect else { continue };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(color.r, color.g, color.b, color.a);
        paint.anti_alias = false;
        pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
    }
    pixmap.take()
}

fn render(options: Option<&DeviceOptions>, scale: f32) -> (Vec<u8>, UploadRoute) {
    let shared = options.map_or_else(common::shared, common::device);
    let (mut window, target) = common::window(&shared, WIDTH, HEIGHT);
    let (mirror, _) = scene(scale);
    window.apply(&mirror.full());
    window.render_full(&target);
    // The target's bytes are B, G, R, A; tiny-skia's are R, G, B, A.
    (common::to_rgba(target.read_pixels(&shared)), window.route())
}

#[test]
fn quad_flat_matches_oracle_exact() {
    let mut pictures = Vec::new();
    for scale in [1.0, 2.0] {
        let (pixels, _) = render(None, scale);
        let (_, quads) = scene(scale);
        let expected = oracle(scale, &quads);
        assert_eq!(
            differing(&pixels, &expected),
            0,
            "at {scale}x the renderer and tiny-skia differ"
        );
        assert!(pixels.chunks(4).any(|p| p != [0; 4]), "the scene draws");
        pictures.push(pixels);
    }
    assert!(
        differing(&pictures[0], &pictures[1]) > 0,
        "the 1x and 2x cases must differ, or the row transform is untested"
    );
}

#[test]
fn mapped_init_needs_no_clear() {
    // A new window's slabs are written only through the mapped pointer
    // before their first use; if wgpu zero-filled them on that use, the
    // rows would collapse and nothing would draw.
    let (pixels, route) = render(None, 1.0);
    assert_eq!(route, UploadRoute::Mapped);
    let (_, quads) = scene(1.0);
    assert_eq!(differing(&pixels, &oracle(1.0, &quads)), 0);
}

#[test]
fn a_metal_adapter_with_mappable_buffers_takes_the_mapped_route() {
    let shared = common::shared();
    assert!(
        shared
            .device()
            .features()
            .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS),
        "the Metal adapter offers mappable primary buffers"
    );
    assert_eq!(
        shared.route(),
        UploadRoute::Mapped,
        "never queue_write unless forced"
    );
}

/// A noop adapter offering `storage` storage buffers per shader stage.
fn noop_adapter(storage: u32) -> wgpu::Adapter {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::NOOP;
    descriptor.backend_options.noop = wgpu::NoopBackendOptions {
        enable: true,
        limits: Some(wgpu::Limits {
            max_storage_buffers_per_shader_stage: storage,
            ..wgpu::Limits::default()
        }),
        ..wgpu::NoopBackendOptions::default()
    };
    let instance = wgpu::Instance::new(descriptor);
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .expect("the noop adapter")
}

#[test]
fn an_adapter_short_of_storage_bindings_is_refused_by_name() {
    // The window's bind groups bind twelve storage buffers to each stage.
    let refused = DeviceShared::from_adapter(&noop_adapter(11), &DeviceOptions::default())
        .expect_err("eleven storage buffers a stage is one short");
    assert!(
        matches!(refused, NoAdapter::Unsupported { .. }),
        "{refused:?}"
    );
    let said = refused.to_string();
    assert!(
        said.contains("noop wgpu backend cannot run the renderer")
            && said.contains("allows 11 storage buffers in one shader stage")
            && said.contains("needs 12 storage buffers a stage"),
        "{said}"
    );
    DeviceShared::from_adapter(&noop_adapter(12), &DeviceOptions::default())
        .expect("twelve storage buffers a stage are enough");
}

#[test]
fn queue_write_route_lands_identical_bytes() {
    let forced = DeviceOptions {
        upload: Some(UploadRoute::QueueWrite),
        ..DeviceOptions::default()
    };
    for scale in [1.0, 2.0] {
        let (mapped, mapped_route) = render(None, scale);
        let (queued, queued_route) = render(Some(&forced), scale);
        assert_eq!(
            (mapped_route, queued_route),
            (UploadRoute::Mapped, UploadRoute::QueueWrite)
        );
        assert_eq!(
            differing(&mapped, &queued),
            0,
            "at {scale}x the routes differ"
        );
    }
}

#[test]
fn the_upload_env_parses_its_routes() {
    assert_eq!(
        kui_render::upload_from_env(Some("queue")),
        Some(UploadRoute::QueueWrite)
    );
    assert_eq!(
        kui_render::upload_from_env(Some("mapped")),
        Some(UploadRoute::Mapped)
    );
    assert_eq!(kui_render::upload_from_env(Some("belt")), None);
    assert_eq!(kui_render::upload_from_env(None), None);
}

#[test]
fn pass_timestamps_read_back_per_frame() {
    let shared = common::shared();
    let config = WindowConfig {
        gpu_timing_frames: 4,
        ..common::small_config()
    };
    let mut window = WindowRenderer::new(&shared, config);
    let target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
    assert!(
        window.has_gpu_timing(),
        "the Metal adapter offers pass timestamps"
    );
    let (mirror, _) = scene(1.0);
    window.apply(&mirror.full());
    let mut times = Vec::new();
    for frames in [3_u64, 6] {
        for _ in 0..frames {
            window.render_full(&target);
        }
        times.clear();
        let invalid_before = window.counters().invalid_gpu_times;
        window.read_gpu_times(&mut times);
        let invalid = window.counters().invalid_gpu_times - invalid_before;
        // At most the last four frames are kept. A pair with a zero tick or
        // an end not after its begin is counted, not read.
        assert_eq!(
            times.len() as u64 + invalid,
            frames.min(4),
            "{times:?}, {invalid} invalid"
        );
        // The read waits for the last frame, so none is invalid: a resolve
        // right behind it read an unwritten end (a reversed pair) under
        // GPU load.
        assert_eq!(invalid, 0, "{times:?}");
        assert!(
            times
                .iter()
                .all(|&ms| ms.is_finite() && ms > 0.0 && ms < 1000.0),
            "{times:?}"
        );
    }
}
