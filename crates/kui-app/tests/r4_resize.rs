//! R4-3 end-to-end tests in `kui-app`:
//! - screen max-size retained backing texture with 0-alloc live resize sweeps
//!   (`Counting` allocator) and `kui-oracle` pixel exactness,
//! - counted reallocation when growing past backing capacity or moving to a
//!   larger display (`WindowEvent::DisplayChanged`),
//! - overflowed delta carrying a resize: skips `fit` & `render`, keeps the last
//!   drawn extent, composites with exact `WindowOptions::background` edge bytes
//!   and 0 stale texels (`shrink_then_grow_shows_no_stale_texel`), counts
//!   `CoreWindow::overflow_resize_presents`, and recovers on the next FULL
//!   frame,
//! - real `kui_render::FullReason` outcomes wired into `FrameTimings` under
//!   `--features metrics`.

use std::time::Duration;

use image::RgbaImage;
use kui_app::Viewport;
use kui_app::testing::{Env, Harness, Step, device};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{self, Body, BuildCx, PaintCx, Rd, lane};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_host::event::{WindowEvent, WindowGeometry};
use kui_oracle::{Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, KindId, Paint, QuadRec, RowIndex, RowKind, RowLocal, RowResolved, flags,
};
use kui_render::RetainedTarget;
use kui_render::regions::{AllocRegion, current_index};
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = Counting::tagged(current_index);

/// Two tiles under the root: a background backdrop quad covering the full
/// backing size and a small accent quad near the top-left. Changing either
/// tile's colour dirties only that child's Paint lane.
struct SceneRoot {
    backdrop: Color,
    accent: Color,
    backdrop_node: Option<NodeId>,
    accent_node: Option<NodeId>,
}

impl SceneRoot {
    fn new(backdrop: Color, accent: Color) -> Self {
        Self {
            backdrop,
            accent,
            backdrop_node: None,
            accent_node: None,
        }
    }

    const BACKDROP_RECT: [f32; 4] = [0.0, 0.0, 2000.0, 2000.0];
    const ACCENT_RECT: [f32; 4] = [16.0, 14.0, 76.0, 54.0];
}

struct RectNode {
    rect: [f32; 4],
    color: Color,
}

impl Body for RectNode {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect(self.rect, Paint::Literal(self.color));
    }
}

impl Body for SceneRoot {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let root = cx.node();
        if self.backdrop_node.is_none() {
            let spec = MountSpec {
                reserve: RecordReserve::NONE.records(KindId::Quad, 1),
                ..MountSpec::new(NodeKind::new(1))
            }
            .segment(SegmentSpec::default());
            let back = cx
                .mount(
                    Some(root),
                    At::End,
                    spec,
                    RectNode {
                        rect: Self::BACKDROP_RECT,
                        color: self.backdrop,
                    },
                )
                .expect("backdrop node");
            let accent = cx
                .mount(
                    Some(root),
                    At::End,
                    spec,
                    RectNode {
                        rect: Self::ACCENT_RECT,
                        color: self.accent,
                    },
                )
                .expect("accent node");
            self.backdrop_node = Some(back);
            self.accent_node = Some(accent);
        }
        let back = self.backdrop_node.expect("backdrop");
        let node = cx.body_mut::<RectNode>(back).expect("backdrop body");
        if node.color != self.backdrop {
            node.color = self.backdrop;
            cx.dirty(back, LaneBits::from_bits(1 << phase::PAINT));
        }
        let accent = self.accent_node.expect("accent");
        let node = cx.body_mut::<RectNode>(accent).expect("accent body");
        if node.color != self.accent {
            node.color = self.accent;
            cx.dirty(accent, LaneBits::from_bits(1 << phase::PAINT));
        }
    }
}

fn edit_scene(harness: &mut Harness, edit: impl FnOnce(&mut SceneRoot)) {
    let root = harness.root();
    harness.edit_body::<SceneRoot, _>(root, LaneBits::from_bits(1 << phase::BUILD), edit);
}

fn assert_matches_oracle(harness: &Harness) {
    let scene_body = harness
        .core()
        .body::<SceneRoot>(harness.root())
        .expect("SceneRoot");
    let vp = harness.core().viewport();
    let root_row = RowLocal::new(None, RowKind::Affine).with_affine([
        [vp.scale, 0.0],
        [0.0, vp.scale],
        [0.0, 0.0],
    ]);
    let rows = [RowResolved::new(
        root_row.affine,
        1.0,
        RowLocal::NO_CLIP,
        RowResolved::UNCLIPPED_BOX,
    )];
    let items = [
        Item::Quad(
            QuadRec::new(
                SceneRoot::BACKDROP_RECT,
                Paint::Literal(scene_body.backdrop),
                RowIndex::ZERO,
            )
            .with_common_flags(flags::SNAP),
        ),
        Item::Quad(
            QuadRec::new(
                SceneRoot::ACCENT_RECT,
                Paint::Literal(scene_body.accent),
                RowIndex::ZERO,
            )
            .with_common_flags(flags::SNAP),
        ),
    ];
    let expected = kui_oracle::render(
        &Scene {
            width: vp.width,
            height: vp.height,
            clear: [0.0; 4],
            rows: &rows,
            palette: &[],
            dashes: &DashEntry::default_table(),
        },
        &items,
    );
    let mut pixels = harness.pixels();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let actual = RgbaImage::from_raw(vp.width, vp.height, pixels).expect("image dims");
    let report = expected.compare(&actual, OracleTolerance::EXACT);
    assert!(
        report.passed,
        "viewport {}x{} scale {}: {report}",
        vp.width, vp.height, vp.scale
    );
}

fn read_texture(texture: &wgpu::Texture) -> Vec<u8> {
    let shared = device();
    let (width, height) = (texture.width(), texture.height());
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("r4_resize drawable readback"),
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
    shared
        .wait(&index, Duration::from_secs(10))
        .expect("readback completes");
    slice
        .get_mapped_range()
        .expect("mapped")
        .chunks(row as usize)
        .take(height as usize)
        .flat_map(|line| line[..(width * 4) as usize].iter().copied())
        .collect()
}

/// Live resize steps inside `max_drawable_px` allocate nothing on the app or
/// renderer side (`Counting` + 0 target reallocations) and match `kui-oracle`
/// byte-for-byte; growing past `max_drawable_px` or moving to a larger display
/// (`DisplayChanged`) reallocates (counted) and redraws cleanly.
#[test]
fn live_resize_within_screen_max_allocates_zero_and_matches_oracle() {
    let initial = Viewport {
        width: 400,
        height: 300,
        scale: 2.0,
    };
    let mut harness = Harness::new(
        Env::PANEL
            .with_viewport(initial)
            .with_max_drawable_px(Some((1024, 768)))
            .with_pixels(),
        SceneRoot::new(Color::rgb(26, 44, 72), Color::rgb(230, 80, 40)),
    );
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(drawing.target().size(), (400, 300));
        assert_eq!(drawing.target().texture_size(), (1024, 768));
        assert_eq!(drawing.target().blur_clamp_max(), [399, 299]);
        assert_eq!(drawing.target_reallocations(), 0);
    }
    assert_matches_oracle(&harness);

    // Live-resize sweep across varied sizes inside the 1024x768 backing texture:
    // zero app allocs, zero renderer-own allocs, zero backing reallocations.
    let sizes: [(u32, u32); 8] = [
        (160, 120),
        (240, 180),
        (360, 260),
        (512, 384),
        (420, 200),
        (280, 340),
        (480, 360),
        (200, 150),
    ];
    let mut idx = 0usize;
    let counts = harness.assert_no_allocs(40, |harness| {
        let (lw, lh) = sizes[idx % sizes.len()];
        idx += 1;
        harness.send(WindowEvent::Resized {
            geometry: WindowGeometry::from_logical_pixels(lw, lh, 2.0),
        });
    });
    assert_eq!(counts.region(AllocRegion::None as usize).allocs, 0);
    assert_eq!(counts.region(AllocRegion::Own as usize).allocs, 0);
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(drawing.target_reallocations(), 0);
        assert_eq!(drawing.target().texture_size(), (1024, 768));
    }

    // Spot-check oracle pixel exactness at small, wide and full-capacity sizes.
    for (lw, lh) in [(110, 80), (450, 120), (512, 384)] {
        harness.send(WindowEvent::Resized {
            geometry: WindowGeometry::from_logical_pixels(lw, lh, 2.0),
        });
        assert_eq!(harness.step().frames, 1);
        assert_eq!(harness.core().drawing().unwrap().target_reallocations(), 0);
        assert_matches_oracle(&harness);
    }

    // Resize larger than the opening screen's max drawable size -> counted growth.
    harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(600, 450, 2.0),
    });
    assert_eq!(harness.step().frames, 1);
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(drawing.target_reallocations(), 1);
        assert_eq!(drawing.target().size(), (1200, 900));
        assert_eq!(drawing.target().texture_size(), (1200, 900));
        assert_eq!(drawing.target().blur_clamp_max(), [1199, 899]);
    }
    assert_matches_oracle(&harness);

    // Moving to a larger display grows backing capacity and immediately redraws
    // into the freshly allocated texture.
    harness.send(WindowEvent::DisplayChanged {
        display: kui_frame::PaceDisplay {
            id: 2,
            period_ns: 8_333_333,
            kind: kui_frame::RefreshKind::Adaptive,
        },
        max_drawable_px: Some((1600, 1200)),
    });
    let step = harness.step();
    assert_eq!(step.frames, 1, "reallocated backing texture must redraw");
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(harness.core().max_drawable_px(), Some((1600, 1200)));
        assert_eq!(drawing.target_reallocations(), 2);
        assert_eq!(drawing.target().size(), (1200, 900));
        assert_eq!(drawing.target().texture_size(), (1600, 1200));
    }
    assert_matches_oracle(&harness);

    // Moving back to a smaller display does not shrink-reallocate or redraw.
    harness.send(WindowEvent::DisplayChanged {
        display: kui_frame::PaceDisplay {
            id: 1,
            period_ns: 8_333_333,
            kind: kui_frame::RefreshKind::Adaptive,
        },
        max_drawable_px: Some((1024, 768)),
    });
    assert_eq!(harness.step().frames, 0);
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(drawing.target_reallocations(), 2);
        assert_eq!(drawing.target().texture_size(), (1600, 1200));
    }
}

fn assert_composite_edges(
    drawing: &kui_app::Drawing,
    drawable_size: (u32, u32),
    shrunk_size: (u32, u32),
    shrunk_pixels: &[u8],
    expected_edge: [u8; 4],
) {
    let (dw, dh) = drawable_size;
    let (sw, sh) = shrunk_size;
    let shared = device();
    let onto = shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("r4_resize overflow composite drawable"),
        size: wgpu::Extent3d {
            width: dw,
            height: dh,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    drawing
        .renderer()
        .composite(&mut encoder, drawing.target(), &onto);
    shared.submit(encoder.finish());
    let composited = read_texture(&onto);
    let mut wrong = 0usize;
    for y in 0..dh {
        for x in 0..dw {
            let dst = ((y * dw + x) * 4) as usize;
            let expected: [u8; 4] = if x < sw && y < sh {
                let src = ((y * sw + x) * 4) as usize;
                shrunk_pixels[src..src + 4].try_into().expect("px")
            } else {
                expected_edge
            };
            if composited[dst..dst + 4] != expected {
                wrong += 1;
            }
        }
    }
    assert_eq!(
        wrong, 0,
        "overflow-resize composite must show 0 stale texels and exact background edge bytes"
    );
}

/// An overflowed delta carrying a resize skips `fit` and `render`, keeps the
/// retained target at its last drawn extent, composites with exact
/// `WindowOptions::background`-derived edge bytes and 0 stale texels
/// (`shrink_then_grow_shows_no_stale_texel`), counts `overflow_resize_presents`,
/// and draws the new layout on the automatic FULL resync frame.
#[test]
fn overflow_delta_with_resize_skips_render_edges_background_and_recovers_on_full() {
    let background = Color::rgb(28, 56, 84);
    let expected_edge: [u8; 4] = [background.b, background.g, background.r, 255];
    let stale_yellow = Color::rgb(245, 210, 30);
    let shrunk_green = Color::rgb(40, 200, 80);
    let next_blue = Color::rgb(30, 90, 235);

    let mut harness = Harness::new(
        Env::PANEL
            .with_viewport(Viewport {
                width: 400,
                height: 300,
                scale: 1.0,
            })
            .with_max_drawable_px(Some((640, 480)))
            .with_background(background)
            .with_pixels(),
        SceneRoot::new(stale_yellow, Color::rgb(220, 40, 40)),
    );
    assert_matches_oracle(&harness);

    // Shrink to 200x150 and draw green: outer texels in [200..400, 150..300]
    // of the 640x480 backing texture keep stale yellow bytes from the 400x300
    // frame.
    edit_scene(&mut harness, |s| s.backdrop = shrunk_green);
    harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(200, 150, 1.0),
    });
    assert_eq!(harness.step().frames, 1);
    let shrunk_pixels = harness.pixels();
    assert_matches_oracle(&harness);
    {
        let full_tex = harness
            .core()
            .drawing()
            .unwrap()
            .target()
            .read_texture_pixels(&device());
        let stale_at = ((200 * 640 + 300) * 4) as usize;
        assert_eq!(
            &full_tex[stale_at..stale_at + 4],
            &[stale_yellow.b, stale_yellow.g, stale_yellow.r, 255],
            "outer texels still hold stale pre-shrink bytes"
        );
    }

    // Grow to 360x260 on an overflowed delta: must skip fit & render, keep
    // extent (200, 150), present Composite, and count overflow_resize_presents.
    let (frames_before, fence_before) = {
        let r = harness.core().drawing().unwrap().renderer();
        (r.counters().frames, r.last_submission())
    };
    edit_scene(&mut harness, |s| s.backdrop = next_blue);
    harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(360, 260, 1.0),
    });
    harness.core_mut().plant_overflows(1);
    let overflow_step = harness.step();
    assert_eq!(
        (
            overflow_step.builds,
            overflow_step.clean,
            overflow_step.frames
        ),
        (1, 1, 1),
        "overflowed resize presents composite-only without a retained pass: {overflow_step:?}"
    );
    assert_eq!(harness.core().overflow_resize_presents(), 1);
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(drawing.target().size(), (200, 150));
        assert_eq!(drawing.renderer().counters().frames, frames_before);
        assert_eq!(drawing.renderer().last_submission(), fence_before);

        // Composite onto a real 360x260 drawable and verify 0 stale texels and
        // exact background edge bytes.
        assert_composite_edges(
            drawing,
            (360, 260),
            (200, 150),
            &shrunk_pixels,
            expected_edge,
        );
    }

    // Automatic next refresh answers the resync with a FULL delta at 360x260.
    let recover = harness.step();
    assert_eq!(
        (recover.builds, recover.clean, recover.frames),
        (1, 0, 1),
        "resync recovery draws FULL at the new extent: {recover:?}"
    );
    {
        let drawing = harness.core().drawing().expect("drawing");
        assert_eq!(drawing.target().size(), (360, 260));
        assert_eq!(drawing.target_reallocations(), 0);
        assert_eq!(drawing.renderer().counters().frames, frames_before + 1);
    }
    assert_matches_oracle(&harness);
    assert_eq!(
        harness.steps(16),
        Step::default(),
        "settled idle after FULL"
    );
}

#[cfg(feature = "metrics")]
#[test]
fn frame_timings_records_real_renderer_outcomes() {
    use kui_frame::timings::{FullRenderReason, RenderOutcome};

    let mut harness = Harness::new(
        Env::PANEL
            .with_viewport(Viewport {
                width: 240,
                height: 160,
                scale: 1.0,
            })
            .with_max_drawable_px(Some((640, 480)))
            .with_pixels(),
        SceneRoot::new(Color::rgb(20, 30, 40), Color::rgb(200, 50, 50)),
    );
    let mut latest = Vec::new();
    let last_outcome = |harness: &Harness, buf: &mut Vec<_>| {
        buf.clear();
        harness.timings().ring().latest(1, buf);
        buf[0].render_outcome
    };

    // Opening FULL frame.
    assert_eq!(
        last_outcome(&harness, &mut latest),
        Some(RenderOutcome::Full(FullRenderReason::FullDelta))
    );

    // Small accent quad change (< 50% of 240x160) -> Damaged(1).
    edit_scene(&mut harness, |s| s.accent = Color::rgb(50, 220, 90));
    assert_eq!(harness.step().frames, 1);
    assert_eq!(
        last_outcome(&harness, &mut latest),
        Some(RenderOutcome::Damaged(1))
    );

    // Backdrop quad change covers 100% of 240x160 extent (> 50% of extent,
    // even though 240*160 < 13% of the 640x480 backing texture) -> DamageLarge!
    edit_scene(&mut harness, |s| s.backdrop = Color::rgb(80, 90, 110));
    assert_eq!(harness.step().frames, 1);
    assert_eq!(
        last_outcome(&harness, &mut latest),
        Some(RenderOutcome::Full(FullRenderReason::DamageLarge))
    );

    // Resize inside backing texture -> TargetChanged (0 reallocations).
    harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(320, 200, 1.0),
    });
    assert_eq!(harness.step().frames, 1);
    assert_eq!(
        last_outcome(&harness, &mut latest),
        Some(RenderOutcome::Full(FullRenderReason::TargetChanged))
    );
    assert_eq!(harness.core().drawing().unwrap().target_reallocations(), 0);

    // Owed repaint with unchanged scene -> Identical.
    harness.send(WindowEvent::RedrawRequested);
    assert_eq!(harness.step().frames, 1);
    assert_eq!(
        last_outcome(&harness, &mut latest),
        Some(RenderOutcome::Identical)
    );
}
