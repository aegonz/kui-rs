//! Shared by the renderer's GPU tests: the device, small windows, and
//! deltas built from an app-side mirror.

#![allow(dead_code)]

use std::cell::RefCell;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use image::RgbaImage;
use kui_oracle::{
    Glyphs, Item, OracleFrame, OracleReport, OracleTolerance, Sampling, Scene, SeriesRange,
    clip_share, decode, encode, unorm,
};
use kui_records::{
    AA_PAD_PX, DashEntry, DeltaFlags, FrameDelta, Layer, LineRec, PaletteEntry, PropId, QuadRec,
    RangeId, RowIndex, RowKind, RowLocal, RowResolved, SegmentHeader, SegmentId, SeriesDrawRec,
};
use kui_render::{
    ApplyReport, DeviceOptions, DeviceShared, FrameReport, RetainedTarget, SLIM_MIN, WindowConfig,
    WindowRenderer,
};

/// The binary's GPU group (F-480). The shared device has one in-order
/// queue, so a busy pass one test submits holds up every later submission
/// of every other test, readbacks included. A test that draws a busy pass
/// first takes the group alone ([`busy_group`]); every other test takes it
/// shared, in [`shared`]. A test keeps its hold until its thread ends
/// (libtest runs each test on a thread of its own); passes a failed busy test
/// left queued can still run after it.
///
/// The group removes that queueing inside one binary only. A readback still
/// waits behind other processes' GPU work: on loaded floors `layers`, which
/// draws no busy pass, timed out too (F-480), and the merge gate re-runs such
/// a failure.
///
/// The group prefers its shared holders: a test that wants it alone waits
/// until no test holds it, and a test that wants it shared waits only while
/// one runs alone, never behind one still waiting. With std's `RwLock`, which
/// makes new readers wait behind a waiting writer, the damage binary's two
/// runs beside a loaded floor took 17 and 32 s, against 11 and 15 s with
/// this group.
///
/// A test that wants the group alone waits at most until the tests holding it
/// shared end: the binary's tests are finite and none of them waits for a
/// busy test (the longest such wait measured was 13 s). Every wait is in
/// [`shared`] or [`busy_group`], never inside a readback's or the upload
/// ring's wait, so it never counts against their bounds. The wait has no
/// bound of its own: a clock bound would read a test run stopped for minutes
/// (SIGSTOP, a debugger) as a hang.
static GROUP: Group = Group {
    holds: Mutex::new(Holds {
        shared: 0,
        alone: false,
    }),
    changed: Condvar::new(),
};

/// The fewest iterations of a busy pass ([`busy_pipeline`]) that make its
/// test run alone in the GPU group, whatever the size of its target.
/// Lighter passes (`damage_equals_full_redraw`'s 1,000,
/// `incremental_equals_fresh`'s 200) stage a frame now and then over
/// thousands of frames; running those tests alone would serialize the
/// binary's longest tests.
pub const BUSY_ALONE_FROM: u32 = 20_000;

/// A reader-preferring group of tests: [`GROUP`].
struct Group {
    holds: Mutex<Holds>,
    changed: Condvar,
}

/// Who holds the [`Group`].
struct Holds {
    /// Tests holding it shared.
    shared: u32,
    /// Whether a test holds it alone.
    alone: bool,
}

impl Group {
    fn holds(&self) -> MutexGuard<'_, Holds> {
        self.holds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until the calling test can hold the group `alone` (no test holds
    /// it) or shared (no test holds it alone), and take it.
    fn take(&self, alone: bool) -> Hold {
        let mut holds = self.holds();
        while holds.alone || (alone && holds.shared > 0) {
            holds = self
                .changed
                .wait(holds)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if alone {
            holds.alone = true;
        } else {
            holds.shared += 1;
        }
        drop(holds);
        // Alone, the test draws busy passes: it then takes the machine's
        // GPU section too, after the group, so one thread of this binary
        // at most waits for it.
        let gpu = alone.then(|| {
            let test = std::thread::current();
            kui_test_support::gpu_lock::hold(test.name().unwrap_or("a busy test"))
        });
        Hold { alone, _gpu: gpu }
    }
}

/// The calling test's hold on [`GROUP`], given back when its thread ends.
struct Hold {
    alone: bool,
    /// A test alone in the group holds the machine's GPU section
    /// ([`kui_test_support::gpu_lock`]) to its end: its busy passes run on
    /// the GPU from their submit until the test's last read, so they never
    /// run beside another process's. Dropped after the group is given back.
    _gpu: Option<kui_test_support::gpu_lock::GpuSection>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut holds = GROUP.holds();
        if self.alone {
            holds.alone = false;
        } else {
            holds.shared -= 1;
        }
        drop(holds);
        GROUP.changed.notify_all();
    }
}

thread_local! {
    static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
}

/// The Metal device, once per test binary, held shared in the GPU group
/// ([`GROUP`]) unless the calling test runs alone. No adapter is a failure:
/// these tests are never skipped.
pub fn shared() -> Arc<DeviceShared> {
    HOLD.with_borrow_mut(|hold| {
        if hold.is_none() {
            *hold = Some(GROUP.take(false));
        }
    });
    static SHARED: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| device(&DeviceOptions::default())))
}

/// Run the calling test alone in the binary's GPU group ([`GROUP`]): no
/// other test takes the shared device until it ends. Called first in every
/// test that draws a busy pass ([`busy_pipeline`] checks), before anything
/// takes the shared device: a test that holds the group shared cannot then
/// hold it alone.
pub fn busy_group() {
    HOLD.with_borrow_mut(|hold| match hold {
        Some(Hold { alone: true, .. }) => {}
        Some(Hold { alone: false, .. }) => {
            panic!("call common::busy_group() first in the test, before it takes the shared device")
        }
        None => *hold = Some(GROUP.take(true)),
    });
}

/// A device with `options`; panics without an adapter.
pub fn device(options: &DeviceOptions) -> Arc<DeviceShared> {
    DeviceShared::new(options)
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
}

/// A small window's capacities.
pub fn small_config() -> WindowConfig {
    WindowConfig {
        max_quads: 8192,
        max_lines: 8192,
        max_rows: 16,
        max_segments: 1024,
        staging_region_bytes: 256 << 10,
        ..WindowConfig::default()
    }
}

/// A window and a target of `width` × `height`.
pub fn window(
    shared: &Arc<DeviceShared>,
    width: u32,
    height: u32,
) -> (WindowRenderer, RetainedTarget) {
    (
        WindowRenderer::new(shared, small_config()),
        RetainedTarget::new(shared, width, height),
    )
}

/// One segment per entry of `segments`, keyed by position, each written
/// with its quads.
pub struct Mirror {
    pub segments: Vec<Vec<QuadRec>>,
    pub keys: Vec<u64>,
    pub palette: Vec<PaletteEntry>,
    pub root: RowLocal,
}

impl Mirror {
    pub fn header(&self, index: usize) -> SegmentHeader {
        SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("small index"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: self.keys[index],
            clip_group: 0,
        }
    }

    pub fn write_segment(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(self.header(index));
        segment.push(&self.segments[index]);
        segment.finish();
    }

    /// A FULL delta of everything: every segment, the root row and the
    /// whole palette.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.segments.len() {
            self.write_segment(&mut delta, index);
        }
        delta.write_row(root_prop(), self.root);
        delta.write_palette(0, &self.palette).expect("palette fits");
        delta
    }
}

pub fn root_prop() -> PropId {
    PropId::new(0, 0).expect("row 0")
}

/// A root row scaled by `scale` and translated by `dx, dy` device pixels.
pub fn root_row(scale: f32, dx: f32, dy: f32) -> RowLocal {
    RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [dx, dy]])
}

/// A root row that scales the local axes by `sx` and `sy`, then turns them
/// by `degrees` (clockwise on the device, whose y points down), then
/// translates by `dx, dy` device pixels. Its columns stay perpendicular, as
/// paint's rows do.
pub fn turned_row(sx: f32, sy: f32, degrees: f32, dx: f32, dy: f32) -> RowLocal {
    let (sin, cos) = degrees.to_radians().sin_cos();
    RowLocal::new(None, RowKind::Affine).with_affine([
        [cos * sx, sin * sx],
        [-sin * sy, cos * sy],
        [dx, dy],
    ])
}

/// A root row turned by a whole number of quarter turns (clockwise on the
/// device), scaled by `scale`, then translated: exact, with no rounding in
/// the turn.
pub fn quarter_turn_row(turns: u32, scale: f32, dx: f32, dy: f32) -> RowLocal {
    let (ex, ey) = match turns % 4 {
        0 => ([scale, 0.0], [0.0, scale]),
        1 => ([0.0, scale], [-scale, 0.0]),
        2 => ([-scale, 0.0], [0.0, -scale]),
        _ => ([0.0, -scale], [scale, 0.0]),
    };
    RowLocal::new(None, RowKind::Affine).with_affine([ex, ey, [dx, dy]])
}

/// `rows` resolved as the renderer's row table documents it, worked out
/// here on its own for the oracle: each row's affine and opacity composed
/// down from its root, and its device clip box the device box of every
/// Scroll row's viewport at or above it (`params` x0, y0, x1, y1 with
/// x0 < x1 and y0 < y1, in its parent's units), intersected. A row under
/// no viewport keeps [`RowResolved::UNCLIPPED_BOX`]; viewports that share
/// no point leave the box inverted, which [`clip_share`] reads as empty. A
/// Scroll row under a parent whose world's linear part is a positive scale
/// times the identity (its off-diagonals within 1.02e-5 of its larger
/// diagonal, its diagonals within twice that of each other) moves its
/// content by its offset mapped by that part and rounded to whole device
/// pixels (halves away from zero). A parent must come before its children.
///
/// Affines compose here from the root down, where the store composes them
/// from the row up: under scales that are not powers of two the two can
/// differ in the last bit.
pub fn resolve_rows(rows: &[RowLocal]) -> Vec<RowResolved> {
    let mut resolved: Vec<RowResolved> = Vec::with_capacity(rows.len());
    for row in rows {
        let parent = match row.parent() {
            Some(parent) => {
                let at = parent.get() as usize;
                assert!(at < resolved.len(), "a parent comes before its rows");
                resolved[at]
            }
            None => RowResolved::IDENTITY,
        };
        // The parent's linear part maps a vector; `place` maps a point.
        let [axis_x, axis_y, offset] = parent.affine;
        let map = |[x, y]: [f32; 2]| [axis_x[0] * x + axis_y[0] * y, axis_x[1] * x + axis_y[1] * y];
        let place = |point: [f32; 2]| {
            let [x, y] = map(point);
            [x + offset[0], y + offset[1]]
        };
        let [col_x, col_y, origin] = row.affine;
        let mut affine = [map(col_x), map(col_y), place(origin)];
        let scale = axis_x[0];
        let near = 1.02 * 1.0e-5 * scale.max(axis_y[1]);
        let is_scale = scale > 0.0
            && axis_y[1] > 0.0
            && axis_x[1].abs() <= near
            && axis_y[0].abs() <= near
            && (axis_y[1] - scale).abs() <= 2.0 * near;
        if row.row_kind() == Some(RowKind::Scroll) && is_scale {
            let [x, y] = map(origin);
            affine[2] = [offset[0] + x.round(), offset[1] + y.round()];
        }
        let mut clip_box = parent.clip_box;
        let [x0, y0, x1, y1] = row.params;
        if matches!(row.row_kind(), Some(RowKind::Scroll | RowKind::Clip)) && x0 < x1 && y0 < y1 {
            let corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(place);
            let (xs, ys) = (corners.map(|p| p[0]), corners.map(|p| p[1]));
            let low = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
            let high = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
            clip_box = [
                clip_box[0].max(low(xs)),
                clip_box[1].max(low(ys)),
                clip_box[2].min(high(xs)),
                clip_box[3].min(high(ys)),
            ];
        }
        resolved.push(RowResolved::new(
            affine,
            parent.opacity * row.opacity,
            RowLocal::NO_CLIP,
            clip_box,
        ));
    }
    resolved
}

/// Where [`clip_rows`] puts the clipped records' rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clip {
    /// A viewport whose edges fall a fraction into pixels, its turned row
    /// under a row of opacity 0.75.
    Fractional,
    /// A viewport scrolled by a fraction of a pixel: its content moves (by
    /// whole device pixels, as the resolver rounds it), its box does not.
    Scrolled,
    /// A viewport inside another: the boxes intersected.
    Nested,
    /// A viewport under a row turned 10 degrees: its box is the device
    /// box of the turned viewport, all four corners.
    Turned,
    /// Two nested viewports that share no point: nothing draws.
    Disjoint,
    /// A viewport no record reaches: nothing draws.
    Away,
}

impl Clip {
    /// Whether anything shows through the case's box.
    pub const fn draws(self) -> bool {
        !matches!(self, Self::Disjoint | Self::Away)
    }
}

pub const CLIPS: [Clip; 6] = [
    Clip::Fractional,
    Clip::Scrolled,
    Clip::Nested,
    Clip::Turned,
    Clip::Disjoint,
    Clip::Away,
];

/// Rows 1 to 3 of a clip case, under a root row of point units (100 x 64
/// points): row 1 a viewport under the root (a row turned about the
/// frame's centre for [`Clip::Turned`]), row 2 under it (the case's second
/// viewport when it has one), row 3 turned 20 degrees under row 2 about
/// (80, 30). With `cut` false every viewport is open (its box empty, so it
/// clips nothing) and the rows keep their affines: the same scene unclipped.
pub fn clip_rows(clip: Clip, cut: bool) -> [RowLocal; 3] {
    let row = |index| RowIndex::new(index).expect("a small index");
    let view = |params: [f32; 4]| if cut { params } else { [0.0; 4] };
    let mut viewport = RowLocal::new(Some(row(0)), RowKind::Scroll);
    let mut second = RowLocal::new(Some(row(1)), RowKind::Opacity);
    match clip {
        Clip::Fractional => {
            viewport.params = view([12.3, 9.45, 87.7, 52.6]);
            second.opacity = 0.75;
        }
        Clip::Scrolled => {
            viewport.params = view([10.0, 8.5, 90.25, 50.3]);
            viewport.affine = [[1.0, 0.0], [0.0, 1.0], [-6.6, 3.3]];
        }
        Clip::Nested => {
            viewport.params = view([5.0, 5.0, 60.0, 55.0]);
            second = RowLocal::new(Some(row(1)), RowKind::Scroll);
            second.params = view([24.7, 0.0, 95.0, 40.45]);
        }
        Clip::Turned => {
            let (sin, cos) = 10f32.to_radians().sin_cos();
            let centre = [50.0, 32.0];
            viewport = RowLocal::new(Some(row(0)), RowKind::Affine).with_affine([
                [cos, sin],
                [-sin, cos],
                [
                    centre[0] - (cos * centre[0] - sin * centre[1]),
                    centre[1] - (sin * centre[0] + cos * centre[1]),
                ],
            ]);
            second = RowLocal::new(Some(row(1)), RowKind::Scroll);
            second.params = view([14.0, 10.0, 86.0, 54.0]);
        }
        Clip::Disjoint => {
            viewport.params = view([0.0, 0.0, 15.0, 32.0]);
            second = RowLocal::new(Some(row(1)), RowKind::Scroll);
            second.params = view([19.0, 36.0, 95.0, 60.0]);
        }
        Clip::Away => viewport.params = view([200.0, 200.0, 210.0, 210.0]),
    }
    let (sin, cos) = 20f32.to_radians().sin_cos();
    let turned = RowLocal::new(Some(row(2)), RowKind::Affine).with_affine([
        [cos, sin],
        [-sin, cos],
        [80.0, 30.0],
    ]);
    [viewport, second, turned]
}

/// The rows a clip case's records sit on: the innermost viewport's (its
/// content and box both, scrolled for [`Clip::Scrolled`]) and the turned
/// row's.
pub fn clip_targets(clip: Clip) -> [RowIndex; 2] {
    let row = |index| RowIndex::new(index).expect("a small index");
    let inner = matches!(clip, Clip::Nested | Clip::Turned | Clip::Disjoint);
    let plain = if inner { row(2) } else { row(1) };
    [plain, row(3)]
}

/// Each texel of `cut` is `open`'s times the pixel's share of `clip`:
/// exactly `open`'s for a pixel wholly inside, clear for one wholly
/// outside, and to the byte between. The box's edge crosses (a share
/// between 0 and 1) a pixel `open` draws exactly when `drawn`.
pub fn assert_cut(name: &str, open: &RgbaImage, cut: &RgbaImage, clip: [f32; 4], drawn: bool) {
    assert!(
        open.pixels().any(|p| p.0[3] > 0),
        "{name}: the open frame draws"
    );
    let mut crossed = 0;
    for (x, y, texel) in cut.enumerate_pixels() {
        let share = clip_share(x as i32, y as i32, clip);
        let [r, g, b, a] = open.get_pixel(x, y).0;
        let want = [
            encode(decode(r) * share),
            encode(decode(g) * share),
            encode(decode(b) * share),
            unorm(f32::from(a) / 255.0 * share),
        ];
        let near = if share == 0.0 {
            texel.0 == [0; 4]
        } else if share == 1.0 {
            texel.0 == [r, g, b, a]
        } else {
            texel
                .0
                .into_iter()
                .zip(want)
                .all(|(got, want)| got.abs_diff(want) <= 1)
        };
        assert!(
            near,
            "{name}: ({x}, {y}) with share {share} is {:?}, not the open {:?} cut to {want:?}",
            texel.0,
            [r, g, b, a]
        );
        crossed += u32::from(share > 0.0 && share < 1.0 && a > 0);
    }
    assert_eq!(
        crossed > 0,
        drawn,
        "{name}: the box's edge crosses {crossed} drawn pixels"
    );
}

/// A full-screen pass whose fragments spin `iterations` times, to keep the
/// GPU busy. Drawn into a frame's own target ahead of its draws, Metal
/// runs the frame's pass after it; the frame's clear hides its pixels.
/// A pass of [`BUSY_ALONE_FROM`] iterations or more only in a test that runs
/// alone in the GPU group ([`busy_group`]).
pub fn busy_pipeline(shared: &DeviceShared, iterations: u32) -> wgpu::RenderPipeline {
    assert!(
        iterations < BUSY_ALONE_FROM
            || HOLD.with_borrow(|hold| matches!(hold, Some(Hold { alone: true, .. }))),
        "a busy pass of {iterations} iterations outside the GPU group: call \
         common::busy_group() first in the test"
    );
    let source = format!(
        "
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{
    let x = f32((i << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(i & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {{
    var acc = p.x * 0.001 + p.y * 0.002;
    for (var i = 0u; i < {iterations}u; i++) {{
        acc = fract(sin(acc) * 43758.547 + p.x);
    }}
    return vec4(acc, acc, acc, 1.0);
}}
"
    );
    let device = shared.device();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("busy"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("busy"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            targets: &[Some(RetainedTarget::FORMAT.into())],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Encode the busy pass into `target`.
pub fn busy_pass(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    target: &RetainedTarget,
) {
    let view = target
        .texture()
        .create_view(&wgpu::TextureViewDescriptor::default());
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("busy"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.draw(0..3, 0..1);
}

/// A busy pass ([`busy_pass`]) into `target`, in a submission of its own:
/// its index, for [`running`]. A frame submitted after it is not done while
/// it runs (the device counts submissions done in order), so a window's
/// check sees that frame running.
pub fn lead_busy(
    shared: &DeviceShared,
    pipeline: &wgpu::RenderPipeline,
    target: &RetainedTarget,
) -> wgpu::SubmissionIndex {
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    busy_pass(&mut encoder, pipeline, target);
    shared
        .submit(encoder.finish())
        .expect("a live device submits")
}

/// Whether submission `index` is still running: one zero-timeout poll.
/// Asked right after a check, `true` proves that everything submitted from
/// `index` on was still running at the check; `false` proves nothing (the
/// GPU may have finished while the test thread was stopped, as a timing
/// check's freeze stops it, or waited for a core).
pub fn running(shared: &DeviceShared, index: &wgpu::SubmissionIndex) -> bool {
    match shared.wait(index, std::time::Duration::ZERO) {
        Ok(()) => false,
        Err(wgpu::PollError::Timeout) => true,
        Err(error) => panic!("polling a busy pass: {error}"),
    }
}

/// How many tries [`until_busy`] makes.
pub const BUSY_TRIES: u32 = 4;

/// Runs `attempt` until it returns `Some`. A test whose check needs a busy
/// pass still running asks [`running`] right after the check and returns
/// `None` when the pass had ended: that try says nothing of the code under
/// test, and the next starts over on a fresh window. Fails after
/// [`BUSY_TRIES`] tries that each found the pass ended: then the pass is not
/// keeping the GPU busy.
pub fn until_busy<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    for tried in 1..=BUSY_TRIES {
        if let Some(done) = attempt() {
            return done;
        }
        eprintln!("the busy pass ended before the check (try {tried} of {BUSY_TRIES})");
    }
    panic!(
        "the busy pass ended before the check in all {BUSY_TRIES} tries: it is not keeping the \
         GPU busy"
    );
}

/// A target's pixels (B, G, R, A) reordered to R, G, B, A.
pub fn to_rgba(mut pixels: Vec<u8>) -> Vec<u8> {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    pixels
}

/// Pixels that differ between two images of 4-byte pixels.
pub fn differing(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len(), "images of different sizes");
    a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| x != y).count()
}

/// A small deterministic generator.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// The frame as a window shows it, as an RGBA image: `target` composited
/// with `window`'s overlay band onto a fresh drawable, read back.
pub fn read_composited(
    shared: &DeviceShared,
    window: &mut WindowRenderer,
    target: &RetainedTarget,
) -> RgbaImage {
    let (width, height) = target.size();
    let device = shared.device();
    let onto = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("composited drawable"),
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
    });
    let row_bytes = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("composited readback"),
        size: u64::from(row_bytes) * u64::from(height),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    window.composite(&mut encoder, target, &onto);
    let index = shared
        .submit(encoder.finish())
        .expect("a live device submits");
    let _band = window.note_band_submission(index);
    let mut copy = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    copy.copy_texture_to_buffer(
        onto.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes),
                rows_per_image: Some(height),
            },
        },
        onto.size(),
    );
    let index = shared.submit(copy.finish()).expect("a live device submits");
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    shared
        .wait(&index, std::time::Duration::from_secs(10))
        .expect("the drawable's readback completes");
    let data = slice.get_mapped_range().expect("mapped readback");
    let pixels = data
        .chunks(row_bytes as usize)
        .take(height as usize)
        .flat_map(|line| line[..(width * 4) as usize].iter().copied())
        .collect();
    RgbaImage::from_raw(width, height, to_rgba(pixels)).expect("width x height pixels")
}

/// The target's pixels as an RGBA image.
pub fn read_image(shared: &DeviceShared, target: &RetainedTarget) -> RgbaImage {
    let (width, height) = target.size();
    let pixels = to_rgba(target.read_pixels(shared));
    RgbaImage::from_raw(width, height, pixels).expect("width x height pixels")
}

/// A scene both the renderer and the oracle draw: root rows by index, a
/// palette, and segments in painter's order (keyed by position).
pub struct OracleScene {
    pub width: u32,
    pub height: u32,
    pub rows: Vec<RowLocal>,
    pub palette: Vec<PaletteEntry>,
    pub segments: Vec<Vec<Item>>,
    /// The window's scale (1 unless set): where a line that snaps only on
    /// scale snaps.
    pub scale: f32,
    /// The series ranges, by range index: each one's plot row, base y and
    /// points (an empty one is not written).
    pub ranges: Vec<SceneRange>,
    /// The series shader's column walk the oracle models
    /// ([`SeriesRange::walk`]); `None` (the default) draws the rule.
    pub walk: Option<usize>,
}

/// A series range of an [`OracleScene`].
#[derive(Clone, Debug, Default)]
pub struct SceneRange {
    /// Its plot row's index in the scene's rows.
    pub plot: usize,
    /// The plot base's y.
    pub base_y: f32,
    /// The points, x and y less the base, a NaN y for a gap marker.
    pub points: Vec<[f32; 2]>,
}

/// A series run's bounds: the whole plane, as paint records them (the plot
/// row's clip box cuts it).
pub const SERIES_BOUNDS: [f32; 4] = [-1.0e30, -1.0e30, 1.0e30, 1.0e30];

impl OracleScene {
    /// An empty `width` × `height` scene whose row 0 is `root`.
    pub fn new(width: u32, height: u32, root: RowLocal, palette: Vec<PaletteEntry>) -> Self {
        Self {
            width,
            height,
            rows: vec![root],
            palette,
            segments: Vec::new(),
            scale: 1.0,
            ranges: Vec::new(),
            walk: None,
        }
    }

    /// Range `index`: `points` under plot row `plot`, its base's y `base_y`.
    pub fn set_range(&mut self, index: usize, plot: usize, base_y: f32, points: Vec<[f32; 2]>) {
        if self.ranges.len() <= index {
            self.ranges.resize(index + 1, SceneRange::default());
        }
        self.ranges[index] = SceneRange {
            plot,
            base_y,
            points,
        };
    }

    /// Write every range with points.
    pub fn write_ranges(&self, delta: &mut FrameDelta) {
        for (index, range) in self.ranges.iter().enumerate() {
            if range.points.is_empty() {
                continue;
            }
            let id = RangeId::new(index as u32, 1).expect("small index");
            let plot = PropId::new(range.plot as u32, 0).expect("small index");
            delta
                .write_range(id, plot, range.base_y, &range.points, false)
                .expect("the range fits");
        }
    }

    /// Add a segment drawn after every segment so far.
    pub fn push(&mut self, items: impl IntoIterator<Item = Item>) {
        self.segments.push(items.into_iter().collect());
    }

    /// Write segment `index`: each stretch of records of one kind is one
    /// run, in item order.
    pub fn write_segment(&self, delta: &mut FrameDelta, index: usize) {
        self.write_segment_in(delta, index, Layer::Base);
    }

    /// [`Self::write_segment`] in `layer`.
    pub fn write_segment_in(&self, delta: &mut FrameDelta, index: usize, layer: Layer) {
        let header = SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("small index"),
            layer,
            root_row: RowIndex::ZERO,
            order_key: index as u64,
            clip_group: 0,
        };
        let mut segment = delta.begin_segment(header);
        let mut quads: Vec<QuadRec> = Vec::new();
        let mut lines: Vec<LineRec> = Vec::new();
        let mut series: Vec<SeriesDrawRec> = Vec::new();
        let flush_series = |segment: &mut kui_records::SegmentRecorder<'_>,
                            series: &mut Vec<SeriesDrawRec>| {
            if series.is_empty() {
                return;
            }
            let flags = series
                .iter()
                .fold(u8::MAX, |flags, draw| flags & draw.run_class());
            let pad = series
                .iter()
                .fold(0.0f32, |pad, draw| pad.max(draw.width * 0.5));
            segment
                .push_with_bounds_flagged(series, SERIES_BOUNDS, pad, flags)
                .expect("one row");
            series.clear();
        };
        for item in &self.segments[index] {
            if !matches!(item, Item::Series(_)) {
                flush_series(&mut segment, &mut series);
            }
            match item {
                Item::Series(draw) => {
                    if !quads.is_empty() {
                        segment.push(&quads);
                        quads.clear();
                    }
                    if !lines.is_empty() {
                        segment.push(&lines);
                        lines.clear();
                    }
                    // One run a range: a series' chunks, in order.
                    if series.last().is_some_and(|last| last.range != draw.range) {
                        flush_series(&mut segment, &mut series);
                    }
                    series.push(*draw);
                }
                Item::Quad(quad) => {
                    if !lines.is_empty() {
                        segment.push(&lines);
                        lines.clear();
                    }
                    quads.push(*quad);
                }
                Item::Line(line) => {
                    if !quads.is_empty() {
                        segment.push(&quads);
                        quads.clear();
                    }
                    lines.push(*line);
                }
                Item::Glyph(glyph) => {
                    // A glyph is its own run, its bounds the whole plane:
                    // the scenes here know no raster's size.
                    if !quads.is_empty() {
                        segment.push(&quads);
                        quads.clear();
                    }
                    if !lines.is_empty() {
                        segment.push(&lines);
                        lines.clear();
                    }
                    segment
                        .push_with_bounds(&[*glyph], [-1.0e5, -1.0e5, 1.0e5, 1.0e5], AA_PAD_PX)
                        .expect("one record");
                }
            }
        }
        flush_series(&mut segment, &mut series);
        if !quads.is_empty() {
            segment.push(&quads);
        }
        if !lines.is_empty() {
            segment.push(&lines);
        }
        segment.finish();
    }

    /// Write row `index` as it is now.
    pub fn write_row(&self, delta: &mut FrameDelta, index: usize) {
        let id = PropId::new(index as u32, 0).expect("small index");
        delta.write_row(id, self.rows[index]);
    }

    /// A FULL delta of everything.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.segments.len() {
            self.write_segment(&mut delta, index);
        }
        for index in 0..self.rows.len() {
            self.write_row(&mut delta, index);
        }
        delta.write_palette(0, &self.palette).expect("palette fits");
        self.write_ranges(&mut delta);
        delta
    }

    /// [`Self::full`] with the segments from `band` on in the overlay band
    /// ([`Layer::Overlay`]): drawn over the composite, after the others, as
    /// the oracle draws them.
    pub fn full_with_band(&self, band: usize) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.segments.len() {
            let layer = if index < band {
                Layer::Base
            } else {
                Layer::Overlay
            };
            self.write_segment_in(&mut delta, index, layer);
        }
        for index in 0..self.rows.len() {
            self.write_row(&mut delta, index);
        }
        delta.write_palette(0, &self.palette).expect("palette fits");
        self.write_ranges(&mut delta);
        delta
    }

    /// The rows as the renderer resolves them ([`resolve_rows`]).
    pub fn resolved_rows(&self) -> Vec<RowResolved> {
        resolve_rows(&self.rows)
    }

    /// The oracle's frame.
    pub fn oracle(&self) -> OracleFrame {
        let rows = self.resolved_rows();
        let dashes = DashEntry::default_table();
        let items: Vec<Item> = self.segments.concat();
        let ranges: Vec<SeriesRange<'_>> = self
            .ranges
            .iter()
            .map(|range| SeriesRange {
                points: &range.points,
                base_y: range.base_y,
                walk: self.walk,
            })
            .collect();
        kui_oracle::render_with_ranges(
            &Scene {
                width: self.width,
                height: self.height,
                clear: [0.0; 4],
                palette: &self.palette,
                rows: &rows,
                dashes: &dashes,
            },
            &Glyphs {
                scale: self.scale,
                slots: &[],
            },
            &ranges,
            &items,
            Sampling::Native,
        )
    }

    /// A window and target that have drawn the scene once, and the apply's
    /// report.
    pub fn drawn(&self) -> (WindowRenderer, RetainedTarget, ApplyReport) {
        let shared = shared();
        let (mut window, target) = window(&shared, self.width, self.height);
        window.set_scale(self.scale);
        let report = window.apply(&self.full());
        window.render_full(&target);
        (window, target, report)
    }

    /// The renderer's frame.
    pub fn render(&self) -> RgbaImage {
        let (_window, target, _) = self.drawn();
        read_image(&shared(), &target)
    }

    /// The renderer's frame with its quads split between the slim and the
    /// full pipeline by `slim_min` and `slim`
    /// ([`WindowRenderer::set_quad_split`]), and the frame's report.
    pub fn render_split(&self, slim_min: u32, slim: bool) -> (RgbaImage, FrameReport) {
        let (image, report, _) = self.render_with(slim_min, slim, true);
        (image, report)
    }

    /// [`Self::render_split`], with full quad draws that hold an inset
    /// shadow taking the inset strip or not (`hollow`,
    /// [`WindowRenderer::set_quad_hollow`]), and the draws that took it.
    pub fn render_with(
        &self,
        slim_min: u32,
        slim: bool,
        hollow: bool,
    ) -> (RgbaImage, FrameReport, u64) {
        let shared = shared();
        let (mut window, target) = window(&shared, self.width, self.height);
        window.set_scale(self.scale);
        window.set_quad_split(slim_min, slim);
        window.set_quad_hollow(hollow);
        window.apply(&self.full());
        let report = window.render_full(&target);
        let hollow_draws = window.counters().encode.hollow_draws;
        (read_image(&shared, &target), report, hollow_draws)
    }

    /// The renderer's frame against the oracle's under `tolerance`. Prints
    /// the report (the calibration evidence with `--nocapture`), and checks
    /// that the oracle's frame is not blank, so a scene that draws nothing
    /// cannot pass. The scene is drawn three times more: every quad by the
    /// full pipeline (each full draw with the inset strip), every slim
    /// quad by the slim one, and every quad with the 4-vertex strip. A
    /// record gives the same pixels whichever pipeline and strip draw it,
    /// so the oracle's check holds for all.
    pub fn compare(&self, name: &str, tolerance: OracleTolerance) -> OracleReport {
        let oracle = self.oracle();
        assert!(
            oracle.image().pixels().any(|p| p.0[3] > 0),
            "{name}: the oracle's frame is blank"
        );
        let drawn = self.render();
        for (what, slim_min, slim, hollow) in [
            ("all full", SLIM_MIN, false, true),
            ("slim cut out", 0, true, true),
            ("4-vertex strips", SLIM_MIN, true, false),
        ] {
            let (other, _, _) = self.render_with(slim_min, slim, hollow);
            let differ = differing(drawn.as_raw(), other.as_raw());
            assert_eq!(differ, 0, "{name}: {differ} pixels differ drawn {what}");
        }
        let report = oracle.compare(&drawn, tolerance);
        println!("{name}: {report}");
        report
    }
}

/// A pixel's colour bytes (sRGB, any channel order with alpha last) at
/// `keep` of their linear value, alpha as is: what a modal's dim of
/// `1 - keep` makes of it (C-dim).
pub fn dimmed_px(pixel: [u8; 4], keep: f32) -> [u8; 4] {
    let dim = |byte: u8| {
        let s = f32::from(byte) / 255.0;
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
    };
    [dim(pixel[0]), dim(pixel[1]), dim(pixel[2]), pixel[3]]
}

/// The worst channel difference between `got` and `want(x, y)` over the
/// pixels of a `width`-wide RGBA8-sized buffer that `inside` picks, and
/// the first pixel at it.
pub fn worst_over(
    got: &[u8],
    want: impl Fn(u32, u32) -> [u8; 4],
    width: u32,
    inside: impl Fn(u32, u32) -> bool,
) -> (u8, Option<(u32, u32)>) {
    let height = (got.len() / 4) as u32 / width;
    let mut worst = (0, None);
    for y in 0..height {
        for x in (0..width).filter(|&x| inside(x, y)) {
            let at = ((y * width + x) * 4) as usize;
            let wanted = want(x, y);
            let off = (0..4)
                .map(|c| got[at + c].abs_diff(wanted[c]))
                .max()
                .unwrap_or(0);
            if off > worst.0 {
                worst = (off, Some((x, y)));
            }
        }
    }
    worst
}
