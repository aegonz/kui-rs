//! The composite: a window's retained target put on a drawable by a render
//! pass, against the copy it replaced; each pixel its own texel; the clear
//! colour past the target; and the sRGB round trip at every level. Needs
//! the Metal adapter; never skipped.

mod common;

use std::time::Duration;

use common::{Mirror, differing, root_row};
use kui_records::{FrameDelta, Paint, PaletteEntry, QuadRec, RowIndex};
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;

/// The longest a readback waits.
const READ_BOUND: Duration = Duration::from_secs(10);

/// A drawable of `width` × `height` in the target's format: a render
/// attachment, read back by a copy, with `extra` usages.
fn drawable(
    shared: &DeviceShared,
    width: u32,
    height: u32,
    extra: wgpu::TextureUsages,
) -> wgpu::Texture {
    shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("test drawable"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | extra,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn encoder(shared: &DeviceShared) -> wgpu::CommandEncoder {
    shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
}

/// Map `buffer` once `index` is done, and return its bytes.
fn mapped(shared: &DeviceShared, buffer: &wgpu::Buffer, index: &wgpu::SubmissionIndex) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    shared
        .wait(index, READ_BOUND)
        .expect("the readback completes");
    slice
        .get_mapped_range()
        .expect("a mapped readback")
        .to_vec()
}

/// `texture`'s pixels (B, G, R, A), rows packed, after every submission so
/// far.
fn read(shared: &DeviceShared, texture: &wgpu::Texture) -> Vec<u8> {
    let (width, height) = (texture.width(), texture.height());
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("test drawable readback"),
        size: u64::from(row) * u64::from(height),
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
                bytes_per_row: Some(row),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    let index = shared.submit(copy.finish()).expect("a live device submits");
    mapped(shared, &buffer, &index)
        .chunks(row as usize)
        .take(height as usize)
        .flat_map(|line| line[..(width * 4) as usize].iter().copied())
        .collect()
}

/// Composite `target` onto `onto`, and submit it alone.
fn composite(
    shared: &DeviceShared,
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    onto: &wgpu::Texture,
) {
    let mut encoder = encoder(shared);
    window.composite(&mut encoder, target, onto);
    shared.submit(encoder.finish());
}

/// Translucent and opaque quads of several colours over a clear target,
/// some past its edges.
fn scene(width: u32, height: u32) -> Mirror {
    let (w, h) = (width as f32, height as f32);
    let quads = [
        ([10.0, 8.0, w * 0.6, h * 0.5], Color::rgb(220, 40, 40)),
        (
            [w * 0.3, h * 0.2, w + 20.0, h * 0.8],
            Color::rgba(40, 200, 80, 140),
        ),
        (
            [-5.5, h * 0.6, w * 0.45, h + 3.0],
            Color::rgba(40, 90, 230, 77),
        ),
        (
            [w * 0.7, 2.25, w * 0.95, h * 0.33],
            Color::rgba(250, 250, 250, 255),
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

/// A window that clears to an opaque colour, not the default transparent,
/// so the clear's bytes are seen.
fn coloured_window(shared: &std::sync::Arc<DeviceShared>) -> WindowRenderer {
    WindowRenderer::new(
        shared,
        WindowConfig {
            clear: wgpu::Color {
                r: 0.2,
                g: 0.5,
                b: 0.05,
                a: 1.0,
            },
            ..common::small_config()
        },
    )
}

/// The bytes the window's own clear stores: a whole redraw of nothing.
fn clear_bytes(shared: &DeviceShared, window: &mut WindowRenderer) -> [u8; 4] {
    let target = RetainedTarget::new(shared, 4, 4);
    window.render_full(&target);
    let pixels = target.read_pixels(shared);
    assert!(
        pixels.chunks(4).all(|p| p == &pixels[..4]),
        "a cleared target is one colour"
    );
    pixels[..4].try_into().expect("a pixel")
}

/// The composite equals the copy it replaced, byte for byte; it submits
/// nothing of the window's own and leaves its frame count and fence
/// alone.
#[test]
fn the_composite_equals_the_copy() {
    let shared = common::shared();
    let (width, height) = (240, 160);
    let (mut window, target) = common::window(&shared, width, height);
    window.apply(&scene(width, height).full());
    window.render_full(&target);
    let (frames, fence) = (window.counters().frames, window.last_submission());
    let composited = drawable(&shared, width, height, wgpu::TextureUsages::empty());
    let copied = drawable(&shared, width, height, wgpu::TextureUsages::COPY_DST);
    let mut both = encoder(&shared);
    window.composite(&mut both, &target, &composited);
    both.copy_texture_to_texture(
        target.texture().as_image_copy(),
        copied.as_image_copy(),
        copied.size(),
    );
    shared.submit(both.finish());
    let (composite, copy) = (read(&shared, &composited), read(&shared, &copied));
    let colours: std::collections::HashSet<&[u8]> = copy.chunks(4).collect();
    assert!(
        colours.len() >= 6,
        "a scene of several colours ({})",
        colours.len()
    );
    assert_eq!(differing(&composite, &copy), 0, "the composite is the copy");
    assert_eq!(
        (window.counters().frames, window.last_submission()),
        (frames, fence),
        "the composite is no frame of the window's own"
    );
}

/// A target whose every texel is unique (blue the column's low byte, green
/// the row, red the column's high byte; alpha varied).
fn unique_texels(width: u32, height: u32) -> Vec<u8> {
    assert!(width <= 1 << 12 && height <= 256, "unique in three bytes");
    (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                [
                    x as u8,
                    y as u8,
                    (x >> 8) as u8,
                    ((x * 7 + y * 13) & 255) as u8,
                ]
            })
        })
        .collect()
}

/// Every drawable pixel the target covers takes its own texel, at the
/// drawable's own coordinates, and every other pixel the window's clear
/// colour (the bytes its own whole redraw clears to): drawables of the
/// target's size, larger, smaller, one pixel, and mixed, including the
/// first and last row and column.
#[test]
fn composite_reads_the_right_texel() {
    let shared = common::shared();
    let mut window = coloured_window(&shared);
    let clear = clear_bytes(&shared, &mut window);
    let (width, height) = (257, 131);
    let texels = unique_texels(width, height);
    let target = RetainedTarget::from_pixels(&shared, width, height, &texels);
    let sizes = [
        (width, height),
        (300, 200),
        (100, 50),
        (1, 1),
        (width, 50),
        (120, height),
        (width + 1, height - 1),
    ];
    for (w, h) in sizes {
        let onto = drawable(&shared, w, h, wgpu::TextureUsages::empty());
        composite(&shared, &mut window, &target, &onto);
        let pixels = read(&shared, &onto);
        let mut wrong = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let expected: [u8; 4] = if x < width && y < height {
                    let texel = ((y * width + x) * 4) as usize;
                    texels[texel..texel + 4].try_into().expect("a texel")
                } else {
                    clear
                };
                if pixels[at..at + 4] != expected {
                    wrong.push((x, y, pixels[at..at + 4].to_vec(), expected));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{w} x {h}: {} pixels wrong, first {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(4)]
        );
    }
}

/// A window composites the target it is given, each target through its
/// own bind group.
#[test]
fn the_composite_follows_its_target() {
    let shared = common::shared();
    let mut window = coloured_window(&shared);
    let (width, height) = (16, 8);
    let first = unique_texels(width, height);
    let second: Vec<u8> = first.iter().map(|byte| 255 - byte).collect();
    let targets = [
        RetainedTarget::from_pixels(&shared, width, height, &first),
        RetainedTarget::from_pixels(&shared, width, height, &second),
    ];
    let onto = drawable(&shared, width, height, wgpu::TextureUsages::empty());
    for (turn, which) in [0, 1, 0].into_iter().enumerate() {
        composite(&shared, &mut window, &targets[which], &onto);
        let expected = if which == 0 { &first } else { &second };
        assert!(
            read(&shared, &onto) == *expected,
            "composite {turn} shows target {which}"
        );
    }
}

/// The window's background as kui-app hands it to the renderer (the
/// palette's colour: linear, premultiplied) comes back as its own sRGB
/// bytes where the composite shows the clear past the target: every grey
/// level, and three colours.
#[test]
fn the_clear_past_the_target_is_the_backgrounds_bytes() {
    let shared = common::shared();
    let target = RetainedTarget::from_pixels(&shared, 2, 2, &[0; 16]);
    let onto = drawable(&shared, 4, 3, wgpu::TextureUsages::empty());
    let colours = (0..=255)
        .map(|level| Color::rgb(level, level, level))
        .chain([
            Color::rgb(30, 60, 90),
            Color::rgb(1, 128, 254),
            Color::rgb(250, 7, 133),
        ]);
    let mut wrong = Vec::new();
    for colour in colours {
        let [r, g, b, a] = PaletteEntry::from_color(colour).rgba.map(f64::from);
        let window = WindowRenderer::new(
            &shared,
            WindowConfig {
                clear: wgpu::Color { r, g, b, a },
                ..common::small_config()
            },
        );
        let mut encoder = encoder(&shared);
        window.composite(&mut encoder, &target, &onto);
        shared.submit(encoder.finish());
        let pixels = read(&shared, &onto);
        // The last pixel: past the 2 x 2 target on both axes.
        let edge = &pixels[pixels.len() - 4..];
        if edge != [colour.b, colour.g, colour.r, 255] {
            wrong.push((colour, edge.to_vec()));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} colours came back otherwise, first {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(4)]
    );
}

/// A composite on a lost device does not panic: wgpu drops its calls, so
/// the composite needs no check of its own (no load a frame).
#[test]
fn a_composite_on_a_lost_device_does_not_panic() {
    // Its own device: destroying the shared one would end the other tests.
    let shared = common::device(&DeviceOptions::default());
    let window = WindowRenderer::new(&shared, common::small_config());
    let target = RetainedTarget::new(&shared, 8, 8);
    let onto = drawable(&shared, 8, 8, wgpu::TextureUsages::empty());
    shared.device().destroy();
    let _ = shared.poll(wgpu::PollType::wait_indefinitely());
    assert!(shared.is_lost(), "destroying the device reports its loss");
    let mut encoder = encoder(&shared);
    window.composite(&mut encoder, &target, &onto);
    drop(encoder);
}

/// The composite decodes each sRGB texel and the drawable's store encodes
/// it again: every one of the 256 levels comes back as it was, on each
/// colour channel alone, on all three, and on alpha (stored linear).
#[test]
fn the_srgb_round_trip_is_exact_at_every_level() {
    let shared = common::shared();
    let mut window = coloured_window(&shared);
    let rows: [fn(u8) -> [u8; 4]; 5] = [
        |l| [l, l, l, 255],
        |l| [l, 0, 0, 255],
        |l| [0, l, 0, 255],
        |l| [0, 0, l, 255],
        |l| [l, 255 - l, l / 3, l],
    ];
    let (width, height) = (256, rows.len() as u32);
    let texels: Vec<u8> = rows
        .iter()
        .flat_map(|row| (0..=255_u8).flat_map(row))
        .collect();
    let target = RetainedTarget::from_pixels(&shared, width, height, &texels);
    let onto = drawable(&shared, width, height, wgpu::TextureUsages::empty());
    composite(&shared, &mut window, &target, &onto);
    let pixels = read(&shared, &onto);
    let wrong: Vec<_> = pixels
        .chunks(4)
        .zip(texels.chunks(4))
        .enumerate()
        .filter(|(_, (got, was))| got != was)
        .map(|(at, (got, was))| {
            (
                at as u32 % width,
                at as u32 / width,
                got.to_vec(),
                was.to_vec(),
            )
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} texels changed, first {:?}",
        wrong.len(),
        width * height,
        &wrong[..wrong.len().min(8)]
    );
}

/// `byte` (sRGB) at `keep` of its linear value.
fn dimmed_byte(byte: u8, keep: f64) -> u8 {
    let s = f64::from(byte) / 255.0;
    let linear = if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    } * keep;
    let s = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// A modal's dim (C-dim) scales every texel the composite puts down, and
/// the clear colour past the target, to `1 - dim` of their linear colour,
/// alpha as is; a delta without the rider keeps it; a dim of 0 composites
/// the same bytes as before the dim existed. No band: the dim alone.
#[test]
fn the_dim_scales_the_texels_and_the_clear() {
    let shared = common::shared();
    let mut window = coloured_window(&shared);
    let clear = clear_bytes(&shared, &mut window);
    let (width, height) = (64, 32);
    let texels = unique_texels(width, height);
    let target = RetainedTarget::from_pixels(&shared, width, height, &texels);
    let (w, h) = (80, 40);
    let onto = drawable(&shared, w, h, wgpu::TextureUsages::empty());
    composite(&shared, &mut window, &target, &onto);
    let plain = read(&shared, &onto);
    let set = |window: &mut WindowRenderer, amount: f32| {
        let mut delta = FrameDelta::new();
        delta.set_base_dim(amount, None);
        window.apply(&delta);
    };
    for (amount, keep) in [(0.4_f32, 0.6), (1.0, 0.0), (0.05, 0.95)] {
        set(&mut window, amount);
        composite(&shared, &mut window, &target, &onto);
        let dimmed = read(&shared, &onto);
        let mut worst = (0, (0, 0));
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let was: [u8; 4] = if x < width && y < height {
                    plain[at..at + 4].try_into().expect("a pixel")
                } else {
                    clear
                };
                let want = [
                    dimmed_byte(was[0], keep),
                    dimmed_byte(was[1], keep),
                    dimmed_byte(was[2], keep),
                    was[3],
                ];
                let off = (0..4)
                    .map(|c| dimmed[at + c].abs_diff(want[c]))
                    .max()
                    .unwrap_or(0);
                if off > worst.0 {
                    worst = (off, (x, y));
                }
            }
        }
        assert!(
            worst.0 <= 1,
            "a dim of {amount}: {} levels off at {:?}",
            worst.0,
            worst.1
        );
    }
    // A delta without the rider keeps the last dim (0.05).
    let kept = read(&shared, &onto);
    window.apply(&FrameDelta::new());
    composite(&shared, &mut window, &target, &onto);
    assert_eq!(read(&shared, &onto), kept, "the dim is kept");
    set(&mut window, 0.0);
    composite(&shared, &mut window, &target, &onto);
    assert_eq!(read(&shared, &onto), plain, "a dim of 0 is no dim");
}
