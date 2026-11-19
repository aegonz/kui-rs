//! First light's scene: [`BARS`] live bars (rounded quads, one segment
//! each) and a crosshair (two lines) that follows the pointer.
//!
//! The crosshair moves by its rows alone: the horizontal line sits on row
//! 1, translated by the pointer's y, the vertical one on row 2, translated
//! by its x, both under the root row (the window's scale). A pointer move
//! is two row writes and no record write, as the renderer plan has it for
//! the crosshair. A bar tick shifts the heights one bar left, adds a new
//! one on the right and rewrites every bar's segment.

use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PropId, QuadRec,
    RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;
use kui_types::Color;

/// Bars across the window.
pub const BARS: usize = 48;
/// The crosshair's segments, after the bars'.
const H_LINE: usize = BARS;
const V_LINE: usize = BARS + 1;
/// The crosshair's rows (row 0 is the root).
const H_ROW: u32 = 1;
const V_ROW: u32 = 2;
/// Points around the bars.
const MARGIN: f32 = 24.0;
/// The crosshair's width, in device pixels.
const LINE_PX: f32 = 2.0;

/// The background (sRGB) and the clear it gives the renderer.
pub const BACKGROUND: Color = Color::rgb(16, 18, 24);
/// The crosshair's colour.
pub const CROSSHAIR: Color = Color::rgb(255, 214, 10);

/// The background as the renderer's linear, premultiplied clear.
pub fn clear() -> wgpu::Color {
    let linear = |byte: u8| {
        let c = f64::from(byte) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    wgpu::Color {
        r: linear(BACKGROUND.r),
        g: linear(BACKGROUND.g),
        b: linear(BACKGROUND.b),
        a: 1.0,
    }
}

/// The app side of the scene.
#[derive(Debug, Clone)]
pub struct DemoScene {
    /// The window's content size in points.
    width: f32,
    height: f32,
    /// Device pixels per point.
    scale: f32,
    /// Each bar's height, 0 to 1 of the bars' area.
    heights: [f32; BARS],
    rng: u64,
}

impl DemoScene {
    /// The scene for a `width` × `height` point window at `scale`.
    pub fn new(width: f32, height: f32, scale: f32) -> Self {
        let mut scene = Self {
            width,
            height,
            scale,
            heights: [0.5; BARS],
            rng: 0x2545_f491_4f6c_dd1d,
        };
        for index in 0..BARS {
            scene.heights[index] =
                scene.next_height(index.checked_sub(1).map(|i| scene.heights[i]));
        }
        scene
    }

    /// The window's content width in points.
    pub const fn width(&self) -> f32 {
        self.width
    }

    /// The window's content height in points.
    pub const fn height(&self) -> f32 {
        self.height
    }

    /// The target's size in device pixels.
    pub fn target_size(&self) -> (u32, u32) {
        let px = |points: f32| ((points * self.scale).round() as u32).max(1);
        (px(self.width), px(self.height))
    }

    /// A window's capacities for the scene: small, with room to spare.
    pub fn config() -> WindowConfig {
        WindowConfig {
            max_quads: 4096,
            max_lines: 4096,
            transient_records: 256,
            budget_bytes: 1 << 20,
            max_rows: 16,
            max_segments: 4096,
            max_runs: 4096,
            max_pending_frees: 4096,
            staging_region_bytes: 256 << 10,
            clear: clear(),
            gpu_timing_frames: 0,
        }
    }

    /// A delta shell sized so a steady frame's reset and refill allocate
    /// nothing.
    pub fn delta() -> FrameDelta {
        FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 64 << 10,
            segments: 256,
            runs: 256,
            edits: 64,
            ids: 256,
        })
    }

    /// Reset `delta` to everything: every bar, the crosshair at `pointer`
    /// (points), the three rows, as a FULL delta.
    pub fn full(&self, pointer: (f32, f32), delta: &mut FrameDelta) {
        delta.reset();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..BARS {
            self.write_bar(index, delta);
        }
        let h_line = LineRec::new(
            [0.0, 0.0],
            [self.width, 0.0],
            LINE_PX,
            Self::cross(),
            row(H_ROW),
        );
        let v_line = LineRec::new(
            [0.0, 0.0],
            [0.0, self.height],
            LINE_PX,
            Self::cross(),
            row(V_ROW),
        );
        for (segment, line) in [(H_LINE, h_line), (V_LINE, v_line)] {
            let line = line
                .with_cap(LineCap::Butt)
                .with_common_flags(flags::PIXEL_FIXED);
            let mut recorder = delta.begin_segment(header(segment));
            recorder.push(&[line]);
            recorder.finish();
        }
        let root = RowLocal::new(None, RowKind::Affine).with_affine([
            [self.scale, 0.0],
            [0.0, self.scale],
            [0.0, 0.0],
        ]);
        delta.write_row(prop(0), root);
        self.move_pointer(pointer, delta);
    }

    /// Add the crosshair's move to `pointer` (points) to `delta`: two row
    /// writes.
    pub fn move_pointer(&self, (x, y): (f32, f32), delta: &mut FrameDelta) {
        let under_root = RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine);
        delta.write_row(prop(H_ROW), under_root.with_translation(0.0, y));
        delta.write_row(prop(V_ROW), under_root.with_translation(x, 0.0));
    }

    /// Shift the bars one to the left, add a new one, and add every bar's
    /// segment to `delta`.
    pub fn tick_bars(&mut self, delta: &mut FrameDelta) {
        self.heights.copy_within(1.., 0);
        self.heights[BARS - 1] = self.next_height(Some(self.heights[BARS - 2]));
        for index in 0..BARS {
            self.write_bar(index, delta);
        }
    }

    /// Bar `index`'s rect in points: left, top, right, bottom.
    pub fn bar_rect(&self, index: usize) -> [f32; 4] {
        let area = (self.width - 2.0 * MARGIN).max(1.0);
        let slot = area / BARS as f32;
        let floor = self.height - MARGIN;
        let tall = (self.height - 2.0 * MARGIN).max(1.0) * self.heights[index];
        let left = MARGIN + slot * index as f32 + slot * 0.15;
        [left, floor - tall, left + slot * 0.7, floor]
    }

    fn write_bar(&self, index: usize, delta: &mut FrameDelta) {
        let shade = (96.0 + 140.0 * self.heights[index]) as u8;
        let quad = QuadRec::new(
            self.bar_rect(index),
            Paint::Literal(Color::rgb(40, shade, 200)),
            RowIndex::ZERO,
        )
        .with_radii([3.0; 4]);
        let mut recorder = delta.begin_segment(header(index));
        recorder.push(&[quad]);
        recorder.finish();
    }

    fn cross() -> Paint {
        Paint::Literal(CROSSHAIR)
    }

    /// A bounded random walk from `previous`.
    fn next_height(&mut self, previous: Option<f32>) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let step = ((self.rng >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.25;
        (previous.unwrap_or(0.5) + step).clamp(0.08, 0.92)
    }
}

/// When the bars change: every `bars_ms`, or in bursts of `frames`
/// consecutive frames `idle_ms` apart (F-84's isolated frames after idle).
/// Times are ns on any one clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarSchedule {
    every_ns: u64,
    /// The idle between bursts and the frames in each.
    burst: Option<(u64, u32)>,
    /// When the bars are next due; `None` before [`Self::start`] and when
    /// they never change.
    next_ns: Option<u64>,
    /// Frames left in the burst under way.
    left: u32,
}

impl BarSchedule {
    /// A schedule that has not started.
    pub const fn new(bars_ms: u64, idle_burst_ms: Option<u64>, burst_frames: u32) -> Self {
        Self {
            every_ns: bars_ms * 1_000_000,
            burst: match idle_burst_ms {
                Some(idle) => Some((idle * 1_000_000, burst_frames)),
                None => None,
            },
            next_ns: None,
            left: 0,
        }
    }

    /// Start at `now_ns`: the bars are first due one period (or one idle)
    /// later.
    pub fn start(&mut self, now_ns: u64) {
        self.next_ns = match self.burst {
            Some((idle, _)) => Some(now_ns + idle),
            None => (self.every_ns > 0).then_some(now_ns + self.every_ns),
        };
    }

    /// Whether a frame at `now_ns` changes the bars.
    pub fn due(&self, now_ns: u64) -> bool {
        self.left > 0 || self.next_ns.is_some_and(|next| now_ns >= next)
    }

    /// When the render thread must wake for the bars, if no tick wakes it
    /// first; `None` inside a burst, which the link's ticks drive.
    pub const fn next_due_ns(&self) -> Option<u64> {
        if self.left > 0 { None } else { self.next_ns }
    }

    /// A frame at `now_ns` changed the bars.
    pub fn took(&mut self, now_ns: u64) {
        match self.burst {
            Some((idle, frames)) => {
                if self.left == 0 {
                    self.left = frames;
                }
                self.left -= 1;
                if self.left == 0 {
                    self.next_ns = Some(now_ns + idle);
                }
            }
            None => {
                if let Some(next) = self.next_ns.as_mut() {
                    while *next <= now_ns {
                        *next += self.every_ns;
                    }
                }
            }
        }
    }
}

fn row(index: u32) -> RowIndex {
    RowIndex::new(index).expect("a small row")
}

fn prop(index: u32) -> PropId {
    PropId::new(index, 0).expect("a small row")
}

fn header(index: usize) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index as u32, 0).expect("a small segment"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: index as u64 * 16,
        clip_group: 0,
    }
}
