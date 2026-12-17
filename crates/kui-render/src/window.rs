//! One window's renderer: its slabs, store and bind group, fed one
//! [`FrameDelta`] at a time and drawn into a retained target.
//!
//! A frame is `begin_frame` (optional: the completion check, once), any
//! number of `apply` and `write_texture`, then `render` (the product: only
//! what changed is drawn again, and nothing when nothing did) or
//! `render_full` (everything, the reference). Every entry point runs in
//! [`AllocRegion::Own`]; a steady frame allocates nothing there.
//!
//! **What `render` damages from.** The window keeps the picture its last
//! frame left: the target's identity and size, valid only after a frame
//! of `render` that drew. Anything else is full damage: the first frame,
//! another target or size, a `render_full` frame (its `before` may draw
//! into the target) or a per-run one in between, a loss or an early
//! return, a FULL or overflowed delta, a resync request, a palette write,
//! a slot-table write that changes pixels outside its delta's segments
//! (an overwrite or a reset of a slot that showed a raster, a raster that
//! lands after the apply that assigned its slot), a scale change,
//! an encode-mode switch, a texture write while a drawn kind samples
//! textures (none does yet), and any list of the damage past its
//! reservation (`encode::damage`).
//!
//! The split: the window owns everything that is one window's (slabs,
//! store, rows, staging ring, completion record, bind group, counters) and
//! is `Send`, never shared; the [`DeviceShared`] it was made on is shared
//! by every window of the device.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_records::{
    BaseDim, DashEntry, DeltaFlags, EmitterGlobals, EmitterRec, FrameDelta, FrameGlobals, GlyphRec,
    LineRec, PaletteEntry, PresentTime, QuadRec, RowResolved, SeriesDrawRec,
};

use crate::atlas::{GlyphStats, SlotTable};
use crate::composite;
use crate::device::{DeviceShared, LockWaits};
#[cfg(any(test, feature = "readback-diagnostics"))]
use crate::device::{Finished, RECENT};
use crate::encode::{
    CutFallback, DAMAGE_AREAS, DAMAGE_SLOTS, DamageStats, EncodeStats, Encoder, Full, Gathered,
    GpuTimer, Item, Prepared, RING_REGIONS, RING_START, RingWrite,
};
use crate::gpu;
use crate::kinds::{CHART_FREE, DRAWN, Groups, KindSet, Kinds, SERIES, SLOTTED, TARGET_FORMAT};
use crate::regions::AllocRegion;
use crate::store::{
    EmitterTick, Filter, Frame, Grow, MAX_RECORDS, Rows, Store, StoreConfig, StoreStats,
};
use crate::upload::{
    Sink, SlabId, SlabSpec, TextureWrite, UploadRoute, UploadStats, Uploader, WriteBatch,
};

/// Each drawn kind's slab.
const KIND_SLABS: [SlabId; DRAWN.len()] = [
    SlabId::Quads,
    SlabId::Lines,
    SlabId::Glyphs,
    SlabId::SeriesDraws,
];

/// Each drawn kind's record size in bytes.
const RECORD_SIZES: [u64; DRAWN.len()] = [
    size_of::<QuadRec>() as u64,
    size_of::<LineRec>() as u64,
    size_of::<GlyphRec>() as u64,
    size_of::<SeriesDrawRec>() as u64,
];

/// The longest a measurement readback waits for the GPU, in the time the
/// process ran ([`ReadbackWait`]).
const READBACK_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// How much longer a readback past [`READBACK_BOUND`] waits before it
/// panics, so that its panic says how far behind the GPU was.
const READBACK_LATE_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// How long one look at a readback's copy waits on the wall clock.
const READBACK_LOOK: std::time::Duration = std::time::Duration::from_millis(20);

/// The most one gap between two looks counts toward a readback's bounds. A
/// look takes [`READBACK_LOOK`]; a much longer gap is the process being
/// stopped (a debugger, a stop of the test run, a machine asleep) or its
/// thread starved while the GPU went on, and counts only this.
const READBACK_GAP: std::time::Duration = std::time::Duration::from_millis(100);

/// A readback's wait so far, counted look by look: each gap between two
/// looks counts whole up to [`READBACK_GAP`], and only that past it. A stop
/// of the process during the wait so counts at most one gap, while a GPU
/// that never finishes the copy still runs out the bound (on the wall, a
/// thread held past the gap in its looks waits longer than the bound).
#[derive(Debug)]
struct ReadbackWait {
    last: std::time::Instant,
    waited: std::time::Duration,
}

impl ReadbackWait {
    fn start() -> Self {
        Self {
            last: std::time::Instant::now(),
            waited: std::time::Duration::ZERO,
        }
    }

    /// The wait so far, counted up to `now`; an earlier instant counts
    /// nothing.
    fn read_at(&mut self, now: std::time::Instant) -> std::time::Duration {
        self.waited += now.saturating_duration_since(self.last).min(READBACK_GAP);
        self.last = self.last.max(now);
        self.waited
    }

    /// Look at the copy with `look` (a wait of at most the time it is
    /// given: [`DeviceShared::wait`]) until it finds the copy done, `Ok`
    /// with the wait so far, or `bound` has been waited. Past the bound, one
    /// last look that waits for nothing decides: a stop that carried the
    /// count past the bound after a look found the copy not done does not
    /// fail a copy the GPU finished meanwhile. Any other error of a look
    /// returns at once.
    fn until(
        mut self,
        bound: std::time::Duration,
        mut look: impl FnMut(std::time::Duration) -> Result<(), wgpu::PollError>,
    ) -> Result<std::time::Duration, wgpu::PollError> {
        loop {
            let looked = look(READBACK_LOOK);
            let waited = self.read_at(std::time::Instant::now());
            match looked {
                Ok(()) => return Ok(waited),
                Err(wgpu::PollError::Timeout) if waited < bound => {}
                Err(wgpu::PollError::Timeout) => {
                    return look(std::time::Duration::ZERO).map(|()| waited);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// Readbacks waited for in this process (`readback-diagnostics`): the
/// unit tests' proof that [`Readback::read`] notes its wait.
#[cfg(any(test, feature = "readback-diagnostics"))]
static READBACKS: AtomicU64 = AtomicU64::new(0);

/// A readback wait longer than this logs a line to stderr
/// (`readback-diagnostics`, F-503).
#[cfg(any(test, feature = "readback-diagnostics"))]
const SLOW_READBACK: std::time::Duration = std::time::Duration::from_secs(1);

/// Count a readback in [`READBACKS`], and log its wait (counted as
/// [`ReadbackWait`] counts it) when it passed
/// [`SLOW_READBACK`] ([`slow_readback`]): straight to stderr, past libtest's
/// capture, so a floor's output shows every slow readback of every test,
/// passed or failed.
#[cfg(any(test, feature = "readback-diagnostics"))]
fn note_readback(waited: std::time::Duration) {
    READBACKS.fetch_add(1, Ordering::Relaxed);
    if let Some(line) = slow_readback(waited) {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
    }
}

/// The line of a readback wait past [`SLOW_READBACK`], naming the test
/// binary and the test (libtest names each test's thread after it); `None`
/// for a shorter wait.
#[cfg(any(test, feature = "readback-diagnostics"))]
fn slow_readback(waited: std::time::Duration) -> Option<String> {
    (waited > SLOW_READBACK).then(|| {
        let thread = std::thread::current();
        format!(
            "kui-render readback waited {:.1} ms ({}, {})\n",
            waited.as_secs_f64() * 1e3,
            binary_name(),
            thread.name().unwrap_or("an unnamed thread")
        )
    })
}

/// The running binary's name: its file's stem without cargo's `-<hash>`.
#[cfg(any(test, feature = "readback-diagnostics"))]
fn binary_name() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let stem = exe
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    match stem.rsplit_once('-') {
        Some((name, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
            name.to_owned()
        }
        _ => stem,
    }
}

/// Palette slots (the colour word's 16 slot bits).
const PALETTE_SLOTS: u64 = 1 << 16;

/// The dash table's bytes.
const DASH_TABLE_BYTES: u64 = size_of::<[DashEntry; DashEntry::TABLE_LEN]>() as u64;

/// Initial overlay-band emitter slab capacity (records, 64 bytes each; grows on demand).
const INITIAL_EMITTERS: u32 = 64;

/// Size of one [`EmitterRec`] record in bytes.
const EMITTER_RECORD_SIZE: u64 = size_of::<EmitterRec>() as u64;

/// A window's capacities, reserved when it is created.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowConfig {
    /// Quad records the quad slab retains at first (48 bytes each). A
    /// full slab grows (a transition frame, counted `slab_grows`) up to
    /// 2^24 records or the device's largest storage binding.
    pub max_quads: u32,
    /// Line records the line slab retains at first (32 bytes each); it
    /// grows as the quad slab does.
    pub max_lines: u32,
    /// Glyph records the glyph slab retains at first (32 bytes each); it
    /// grows as the quad slab does.
    pub max_glyphs: u32,
    /// Records of each kind that its transient region holds, above the
    /// retained ones: segments past the budget draw from there.
    pub transient_records: u32,
    /// Bytes of retained blocks the window may hold across kinds (class
    /// rounding and blocks waiting to retire included). Past it, segments
    /// take the transient region, counted.
    pub budget_bytes: u64,
    /// Resolved rows (64 bytes each).
    pub max_rows: u32,
    /// Segment indices the store reserves for; larger indices grow it on
    /// a structural frame.
    pub max_segments: u32,
    /// Runs the store reserves for, twice over (a spare table for
    /// compaction); more grow it on a structural frame.
    pub max_runs: u32,
    /// Freed blocks each kind can hold while a staged frame waits for its
    /// submission (16 bytes each). A staged frame whose removals and
    /// segment writes outnumber the room left (frees of the last staged
    /// frames still hold theirs) first waits for the GPU, counted in
    /// `free_queue_waits`. Its own number: raising `max_segments` does not
    /// raise it.
    pub max_pending_frees: u32,
    /// Bytes in each of the staging ring's three regions. It also sizes
    /// the staged-copy list once, at one 32-byte entry per 16 bytes of a
    /// region (4 MB of CPU memory for the default 2 MB region).
    pub staging_region_bytes: u64,
    /// The colour a full redraw clears to, a damaged rect is filled with
    /// before its draws, and the composite shows past the retained target
    /// (linear, premultiplied).
    pub clear: wgpu::Color,
    /// The palette slot whose entry [`Self::clear`] follows (`F-350`), or
    /// `None` to keep it fixed. An apply whose palette writes cover the slot
    /// takes the last entry written to it as the clear colour, which must be
    /// opaque, and reports the change once
    /// ([`WindowRenderer::take_clear_color_changed`]). A translucent entry
    /// is a debug assertion; a release build keeps the clear colour and
    /// reports the entry ([`WindowRenderer::take_clear_slot_non_opaque`]).
    pub clear_slot: Option<u16>,
    /// Frames of pass timestamps kept for [`WindowRenderer::read_gpu_times`];
    /// 0 turns them off.
    pub gpu_timing_frames: u32,
    /// Device pixels per root unit at first ([`WindowRenderer::set_scale`]):
    /// a glyph run whose row maps by this scale and a translation draws its
    /// rasters texel for pixel.
    pub scale: f32,
    /// The longest an apply that assigns glyph slots to rasters not in the
    /// heap yet waits for the device's raster worker, once, at its end
    /// (first use within r). What has not landed by then lands one frame
    /// late ([`WindowRenderer::wants_glyph_landing`]). 0 never waits:
    /// every new glyph is one frame late. No raster worker: no wait.
    pub first_use_wait: std::time::Duration,
}

impl Default for WindowConfig {
    /// About 64 MB of slabs: 1 Mi retained quads (48 MB), 128 Ki retained
    /// lines (4 MB), 64 Ki retained glyphs (2 MB) and 4,096 transient
    /// records of each, 4,096 rows, the 1 MB palette, the 4 KB dash table,
    /// the 64 KB slot table, the order ring (3 MB at first: 256 Ki
    /// instances a region, grown when a frame needs more) and three 2 MB
    /// staging regions; the retained blocks' budget is 54 MB, the whole
    /// retained space, inside the 64 MB per-window store budget. The free
    /// queue holds 2^18 frees per kind (4 MB of CPU memory each), as many
    /// as the segment indices reserved. Scale 1; a first-use wait of
    /// 250 µs, half of r.
    fn default() -> Self {
        Self {
            max_quads: 1 << 20,
            max_lines: 1 << 17,
            max_glyphs: 1 << 16,
            transient_records: 4096,
            budget_bytes: 54 << 20,
            max_rows: 4096,
            max_segments: 1 << 18,
            max_runs: 1 << 18,
            max_pending_frees: 1 << 18,
            staging_region_bytes: 2 << 20,
            clear: wgpu::Color::TRANSPARENT,
            clear_slot: None,
            gpu_timing_frames: 0,
            scale: 1.0,
            first_use_wait: std::time::Duration::from_micros(250),
        }
    }
}

/// The next target's identity.
static NEXT_TARGET: AtomicU64 = AtomicU64::new(1);

/// The retained target a window draws into: sRGB storage, linear blending.
///
/// Its allocated backing texture (`texture_size`) may be larger than its
/// current drawn `extent` (`size`), such as the display's maximum drawable
/// size so live-resize steps within screen bounds allocate nothing. Whole
/// redraws, globals, half-target damage checks, blur-sampling clamps
/// (`[0, extent - 1]`), and the composite all use `extent`.
#[derive(Debug)]
pub struct RetainedTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// The composite's bind group over the view, made with the target, so
    /// no frame makes one.
    composite: wgpu::BindGroup,
    /// Its identity: a window damages only the picture it drew into it.
    id: u64,
    /// Current drawn extent `(width, height)` in device pixels
    /// (`1..=texture.width()`, `1..=texture.height()`).
    extent: (u32, u32),
    /// Backing texture reallocations performed when growing past capacity.
    reallocations: u64,
}

impl RetainedTarget {
    /// The target's format.
    pub const FORMAT: wgpu::TextureFormat = TARGET_FORMAT;

    /// A `width` × `height` target that can be copied out (backing texture
    /// sized to match its initial extent).
    pub fn new(shared: &DeviceShared, width: u32, height: u32) -> Self {
        Self::with_capacity(shared, (width, height), (width, height))
    }

    /// A target with drawn extent `extent` backed by a texture sized to at
    /// least `capacity` (typically the screen's maximum drawable size, clamped
    /// to the device's 2D texture limit) so resizes within `capacity` allocate
    /// nothing.
    pub fn with_capacity(shared: &DeviceShared, extent: (u32, u32), capacity: (u32, u32)) -> Self {
        let limit = shared.max_texture_dimension_2d();
        let ew = extent.0.clamp(1, limit);
        let eh = extent.1.clamp(1, limit);
        let cw = capacity.0.clamp(1, limit).max(ew);
        let ch = capacity.1.clamp(1, limit).max(eh);
        let (texture, view, composite) = Self::allocate(shared, cw, ch);
        Self {
            texture,
            view,
            composite,
            id: NEXT_TARGET.fetch_add(1, Ordering::Relaxed),
            extent: (ew, eh),
            reallocations: 0,
        }
    }

    fn allocate(
        shared: &DeviceShared,
        width: u32,
        height: u32,
    ) -> (wgpu::Texture, wgpu::TextureView, wgpu::BindGroup) {
        let texture = shared.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kui retained target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let composite = composite::group(shared.device(), &shared.composite, &view);
        (texture, view, composite)
    }

    /// A `width` × `height` target holding `pixels` (B, G, R, A:
    /// sRGB-encoded, rows packed), as if a frame had drawn them: a test's
    /// texels of known value. It can also be written by a copy.
    ///
    /// # Panics
    ///
    /// When `pixels` is not `width` × `height` × 4 bytes.
    #[cfg(feature = "testing")]
    pub fn from_pixels(shared: &DeviceShared, width: u32, height: u32, pixels: &[u8]) -> Self {
        assert_eq!(
            pixels.len(),
            (width * height * 4) as usize,
            "a whole target"
        );
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = shared.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kui test target"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        shared.queue().write_texture(
            texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let composite = composite::group(shared.device(), &shared.composite, &view);
        Self {
            texture,
            view,
            composite,
            id: NEXT_TARGET.fetch_add(1, Ordering::Relaxed),
            extent: (width, height),
            reallocations: 0,
        }
    }

    /// The texture.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Current drawn extent `(width, height)` in device pixels.
    pub const fn size(&self) -> (u32, u32) {
        self.extent
    }

    /// Current drawn extent `(width, height)` in device pixels (alias of
    /// [`Self::size`]).
    pub const fn extent(&self) -> (u32, u32) {
        self.extent
    }

    /// Allocated backing texture `(width, height)` in device pixels
    /// (`>= self.extent()` on each axis).
    pub fn texture_size(&self) -> (u32, u32) {
        (self.texture.width(), self.texture.height())
    }

    /// Inclusive maximum texel coordinates `[extent.0 - 1, extent.1 - 1]` for
    /// effect/blur sampling clamps (`r4-design.md:94`): texels past `extent`
    /// may be unwritten or stale after a shrink.
    pub const fn blur_clamp_max(&self) -> [u32; 2] {
        [
            self.extent.0.saturating_sub(1),
            self.extent.1.saturating_sub(1),
        ]
    }

    /// Number of times this target reallocated its backing texture to grow
    /// past its allocated capacity.
    pub const fn reallocations(&self) -> u64 {
        self.reallocations
    }

    /// Update the drawn extent to `(width, height)` in device pixels.
    ///
    /// Returns `true` if the extent changed. When the new extent fits inside
    /// [`Self::texture_size`], only the extent metadata changes (0 allocations
    /// and 0 GPU calls). When it exceeds the backing texture on either axis,
    /// the backing texture reallocates to the max of old and new dimensions on
    /// each axis and [`Self::reallocations`] increments.
    pub fn set_extent(&mut self, shared: &DeviceShared, width: u32, height: u32) -> bool {
        let limit = shared.max_texture_dimension_2d();
        let w = width.clamp(1, limit);
        let h = height.clamp(1, limit);
        if self.extent == (w, h) {
            return false;
        }
        let (tw, th) = self.texture_size();
        if w > tw || h > th {
            let nw = tw.max(w);
            let nh = th.max(h);
            let (texture, view, composite) = Self::allocate(shared, nw, nh);
            self.texture = texture;
            self.view = view;
            self.composite = composite;
            self.id = NEXT_TARGET.fetch_add(1, Ordering::Relaxed);
            self.reallocations += 1;
        }
        self.extent = (w, h);
        true
    }

    /// Ensure the backing texture is at least `(min_width, min_height)` (for
    /// example after moving to a larger display on `DisplayChanged`), keeping
    /// the current [`Self::extent`]. Returns `true` when the backing texture
    /// was reallocated (its contents must then be redrawn).
    pub fn ensure_capacity(
        &mut self,
        shared: &DeviceShared,
        min_width: u32,
        min_height: u32,
    ) -> bool {
        let limit = shared.max_texture_dimension_2d();
        let need_w = min_width.clamp(1, limit);
        let need_h = min_height.clamp(1, limit);
        let (tw, th) = self.texture_size();
        if need_w <= tw && need_h <= th {
            return false;
        }
        let nw = tw.max(need_w);
        let nh = th.max(need_h);
        let (texture, view, composite) = Self::allocate(shared, nw, nh);
        self.texture = texture;
        self.view = view;
        self.composite = composite;
        self.id = NEXT_TARGET.fetch_add(1, Ordering::Relaxed);
        self.reallocations += 1;
        true
    }

    /// Submit a copy of the target's drawn [`Self::extent`] as it will be once
    /// every submission so far has run. Measurement only.
    pub fn copy_out(&self, shared: &DeviceShared) -> Readback {
        let (width, height) = self.size();
        self.copy_region(shared, width, height)
    }

    fn copy_region(&self, shared: &DeviceShared, width: u32, height: u32) -> Readback {
        let _measure = AllocRegion::Measure.enter();
        let row_bytes = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui target readback"),
            size: u64::from(row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        // Measurement only: a copy wgpu did not submit (`None`, a lost
        // device) is a readback that cannot complete, so it fails here, as
        // a readback whose wait fails does ([`late_readback`]).
        let index = shared
            .submit(encoder.finish())
            .expect("the readback copy is submitted (wgpu submits nothing on a lost device)");
        Readback {
            buffer,
            index,
            width,
            height,
            row_bytes,
        }
    }

    /// The target's drawn-extent pixels in its byte order (B, G, R, A:
    /// sRGB-encoded, rows packed), after every submission so far. Measurement
    /// only: it allocates and blocks.
    pub fn read_pixels(&self, shared: &DeviceShared) -> Vec<u8> {
        self.copy_out(shared).read(shared)
    }

    /// Read back the entire backing texture (`self.texture_size()`), including
    /// texels past `self.extent()`: for tests verifying scissor isolation.
    #[cfg(feature = "testing")]
    pub fn read_texture_pixels(&self, shared: &DeviceShared) -> Vec<u8> {
        let (width, height) = self.texture_size();
        self.copy_region(shared, width, height).read(shared)
    }
}

/// A copy of a target on its way to the CPU.
#[derive(Debug)]
pub struct Readback {
    buffer: wgpu::Buffer,
    index: wgpu::SubmissionIndex,
    width: u32,
    height: u32,
    row_bytes: u32,
}

impl Readback {
    /// Wait for the copy and return its pixels, rows packed, in the
    /// target's byte order.
    ///
    /// # Panics
    ///
    /// When the copy is not done after 10 s of waiting; the panic waits up
    /// to 30 s more first, to say how far behind the GPU was. Both waits
    /// count only the time the process ran: a stop of the process while it
    /// waits (a debugger, a stop of the test run), or its thread held as
    /// long, counts at most 100 ms.
    pub fn read(self, shared: &DeviceShared) -> Vec<u8> {
        let _measure = AllocRegion::Measure.enter();
        let slice = self.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let waited = match ReadbackWait::start()
            .until(READBACK_BOUND, |bound| shared.wait(&self.index, bound))
        {
            Ok(waited) => waited,
            Err(error) => late_readback(shared, &self.index, &error),
        };
        #[cfg(any(test, feature = "readback-diagnostics"))]
        note_readback(waited);
        #[cfg(not(any(test, feature = "readback-diagnostics")))]
        let _ = waited;
        let data = slice.get_mapped_range().expect("a mapped readback");
        let mut pixels = Vec::with_capacity((self.width * self.height * 4) as usize);
        for row in data
            .chunks(self.row_bytes as usize)
            .take(self.height as usize)
        {
            pixels.extend_from_slice(&row[..(self.width * 4) as usize]);
        }
        pixels
    }
}

/// A readback whose wait failed: panic. A wait past [`READBACK_BOUND`] first
/// waits up to [`READBACK_LATE_BOUND`] more, both counted as
/// [`ReadbackWait`] counts, and the panic gives the whole
/// wait ([`late_readback_message`]), or says the copy was still not done: a
/// GPU running far behind, or one that never finished the copy. The wait
/// starts after the copy's submit, so the GPU was at least that far behind.
/// With `readback-diagnostics` (test builds only), it also says whether
/// the GPU finished any submission in the extra wait ([`late_progress`],
/// F-503): a GPU still finishing work is slow; one that finished none in
/// those 30 s is stuck, or is running a single submission longer than that.
/// That part comes last, so the panic still matches the failure
/// classifiers.
#[cold]
fn late_readback(
    shared: &DeviceShared,
    index: &wgpu::SubmissionIndex,
    error: &wgpu::PollError,
) -> ! {
    assert!(
        matches!(error, wgpu::PollError::Timeout),
        "the readback copy completes: {error:?}"
    );
    #[cfg(any(test, feature = "readback-diagnostics"))]
    let at_bound = shared.finished();
    let after = ReadbackWait::start().until(READBACK_LATE_BOUND, |bound| shared.wait(index, bound));
    #[cfg(not(any(test, feature = "readback-diagnostics")))]
    let message = late_readback_message(after);
    #[cfg(any(test, feature = "readback-diagnostics"))]
    let message = {
        note_readback(READBACK_BOUND + *after.as_ref().unwrap_or(&READBACK_LATE_BOUND));
        let progress = late_progress(at_bound, shared.finished());
        format!("{}; {progress}", late_readback_message(after))
    };
    panic!("{message}");
}

/// The panic of a readback past [`READBACK_BOUND`], from how long after the
/// bound its copy was done, or the error of the wait that gave up
/// [`READBACK_LATE_BOUND`] later (both waits counted as [`ReadbackWait`]
/// counts them). It gives the whole wait against the upload
/// ring's [`WAIT_BOUND`](crate::upload::WAIT_BOUND): a GPU further behind than
/// that also made the ring reuse regions the GPU may still have read. It
/// starts as the bound's panic did before (`the readback copy completes:
/// Timeout`), the text failure classifiers match.
fn late_readback_message(after: Result<std::time::Duration, wgpu::PollError>) -> String {
    let bound = READBACK_BOUND.as_secs_f64();
    let ring = crate::upload::WAIT_BOUND.as_secs_f64();
    let (state, waited, error) = match after {
        Ok(late) => ("done", bound + late.as_secs_f64(), String::new()),
        Err(error) => (
            "still not done",
            bound + READBACK_LATE_BOUND.as_secs_f64(),
            format!("; {error:?}"),
        ),
    };
    let past = waited - ring;
    format!(
        "the readback copy completes: Timeout; the copy was {state} {waited:.1} s into its \
         wait, {past:.1} s past the upload ring's {ring:.0} s wait bound (the readback's is \
         {bound:.0} s{error})"
    )
}

/// Whether the device's newest finished submission advanced between
/// `at_bound` and `after`, a late readback's extra wait. A ring with no
/// finished submission at the end cannot say: newer submissions may have
/// pushed the last finished one out.
#[cfg(any(test, feature = "readback-diagnostics"))]
fn late_progress(at_bound: Finished, after: Finished) -> String {
    let finished = |at: Finished| match at.newest {
        Some(newest) => format!("#{newest} of {}", at.submitted),
        None => format!("none of the newest {RECENT} of {}", at.submitted),
    };
    let advance = match (at_bound.newest, after.newest) {
        (Some(was), Some(now)) if now > was => format!("it advanced by {}", now - was),
        (Some(_), Some(_)) => "it did not advance".to_owned(),
        (None, Some(_)) => "it advanced".to_owned(),
        (_, None) => "not seen to advance".to_owned(),
    };
    format!(
        "the newest finished submission was {} at the bound and {} after the extra wait: \
         {advance}",
        finished(at_bound),
        finished(after)
    )
}

/// What one [`WindowRenderer::apply`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ApplyReport {
    /// The frame writes in place (its completion check passed, or the
    /// route has none); otherwise its writes are staged.
    pub in_place: bool,
    /// Record bytes written: the sum of the drawn runs' bytes. Series
    /// ranges' bytes are counted apart ([`Self::range_bytes`]), so a pan or
    /// a hover over a chart writes 0 record bytes.
    pub record_bytes: u64,
    /// Series range bytes written: points and headers.
    pub range_bytes: u64,
    /// Resolved-row bytes written.
    pub row_bytes: u64,
    /// Palette bytes written.
    pub palette_bytes: u64,
    /// Transient-region bytes written (the over-budget path).
    pub transient_bytes: u64,
    /// Slot-table bytes written: 16 per glyph slot whose entry changed.
    pub slot_bytes: u64,
    /// Segment writes and removals in the delta.
    pub changed_segments: u32,
    /// The app thread must publish a FULL delta: the delta overflowed
    /// (nothing of it was drawn), an upload wait hit its bound since the
    /// last apply (a slab may hold stale bytes until it is rewritten), or
    /// the slabs' contents were lost and this delta is not FULL (nothing of
    /// it was applied).
    pub resync_requested: bool,
    /// Nanoseconds in the store's structural passes (rekeys, removals,
    /// placement, order edits and the rekeys' check; the record copies are
    /// left out, and the draw list
    /// is timed in [`FrameReport::draw_list_ns`]). Only with the `metrics`
    /// feature; 0 without.
    pub structure_ns: u64,
}

/// What a frame drawn with [`WindowRenderer::render`] did to its target.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Redrawn whole: cleared, and every run drawn (always so for
    /// [`WindowRenderer::render_full`]).
    #[default]
    Full,
    /// Only this many damaged rects were filled and drawn again
    /// ([`WindowRenderer::damage_rects`]).
    Damaged(u32),
    /// Nothing changed: nothing was drawn or submitted, and the target holds
    /// the frame already (its staged copies, if any, went out alone).
    IdenticalComposite,
}

/// Why a frame redrew its retained target whole rather than in damaged rects
/// ([`Outcome::Full`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FullReason {
    /// First frame on the target (without a FULL delta), or the target, drawn
    /// extent, scale, clear colour or dash table changed.
    TargetChanged,
    /// A FULL delta, resync rebuild after content loss, or palette/glyph/
    /// texture update that invalidated the whole target.
    FullDelta,
    /// A whole-table row update invalidated incremental damage.
    RowsWhole,
    /// Damaged rects exceeded half the target's drawn extent.
    DamageLarge,
    /// A damage buffer or reservation overflowed.
    DamageOverflow,
    /// A damaged box had non-finite bounds.
    DamageUnbounded,
    /// Caller explicitly requested [`WindowRenderer::render_full`] or layered
    /// damage was unavailable.
    Forced,
}

/// What one [`WindowRenderer::render`] or [`WindowRenderer::render_full`]
/// did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameReport {
    /// The frame's number; the first is 1. An identical composite submits
    /// no frame and takes no number: 0.
    pub frame: u64,
    /// What the frame did to its target.
    pub outcome: Outcome,
    /// Why the frame redrew whole when [`Self::outcome`] is [`Outcome::Full`]
    /// (and the frame was actually drawn: `None` on `Damaged`,
    /// `IdenticalComposite`, `device_lost`, or `awaiting_resync`).
    pub full_reason: Option<FullReason>,
    /// Pixels the damaged rects cover (a damaged frame only).
    pub damage_pixels: u64,
    /// Draw calls (a damaged frame's fills included).
    pub draws: u32,
    /// Of `draws`, those by the full quad pipeline, which draws inset
    /// shadows and gradients; the other quad draws are by the slim one.
    pub full_draws: u32,
    /// Of `draws`, those by the colour glyph pipeline, which draws RGBA
    /// rasters as well as coverage ones: glyph runs not flagged
    /// `kui_records::Run::SLIM`, and slim ones drawn with them; the other
    /// glyph draws are by the plain one.
    pub color_draws: u32,
    /// Instances drawn: on a frame drawn whole, the order lists' spare
    /// slots included (`spare_slots`); on a frame drawn in rects, the
    /// damage lists' (which keep none).
    pub instances: u32,
    /// Frame-globals bytes written (when the target size or the scale
    /// changed, or lost slab contents were rebuilt).
    pub globals_bytes: u64,
    /// Dash-table bytes written: the window's first frame, and the first
    /// after a FULL delta rebuilt lost slab contents.
    pub dash_bytes: u64,
    /// Nothing was submitted: the device is lost.
    pub device_lost: bool,
    /// Nothing was submitted: the slabs' contents were lost and no FULL
    /// delta has rebuilt them, so the target keeps its last picture.
    pub awaiting_resync: bool,
    /// Effect barriers: each ended a pass and loaded the target in the
    /// next.
    pub effect_barriers: u32,
    /// Slots of the cached full order lists, the spare slots a list keeps
    /// for patching included (they draw nothing): what a frame drawn whole
    /// draws, reported on every frame. A frame drawn in damaged rects while
    /// the lists wait for a build reports the last built lists'.
    pub ordered_instances: u32,
    /// Of `ordered_instances`, the spare slots: on a frame drawn whole,
    /// `instances` less these are the records drawn. While the lists wait
    /// for a build after a patch that failed partway, it counts the entries
    /// that patch wrote.
    pub spare_slots: u32,
    /// Bytes written to the order ring: 4 a slot (at least 16) when the
    /// lists were built again or a patched list went whole to a free
    /// region, the rewritten slots' when they were patched in place, else
    /// 0.
    pub order_bytes: u64,
    /// Bytes of a damaged frame's lists, written to the ring's damage area:
    /// 4 a slot, at least 16 (0 when its rects draw only directly).
    pub damage_bytes: u64,
    /// The draw lists were built again, on a frame drawn whole: the painter
    /// list's structure or a layer changed, or entries' addresses did and
    /// the lists had no room for them, on this frame or on one drawn in
    /// damaged rects since the last build. A frame drawn in damaged rects,
    /// or not drawn, never builds them: it does not read them (F-771).
    pub lists_built: bool,
    /// The draw lists were patched in place: only entries' first records
    /// or counts changed.
    pub lists_patched: bool,
    /// The draw lists were built on this frame drawn whole only because
    /// frames drawn in damaged rects (or not drawn) since the last build
    /// left them waiting: its own changes asked for no build (F-771). Only
    /// with the `metrics` feature; false without.
    pub lists_built_deferred: bool,
    /// Footprints computed, of runs and container groups.
    pub footprint_writes: u32,
    /// Layer offsets computed, of runs and container groups.
    pub layer_writes: u32,
    /// Entries the layering walked in passes over a whole group or the
    /// whole painter list (footprints, offsets, a group's profile, the
    /// absolute layers): the measure of a frame's cost that grows with the
    /// scene. Small on a frame layered from what changed: only the groups
    /// it layered whole, such as a group of a few entries with a seed.
    pub entries_walked: u32,
    /// Container groups the layering visited, counted once for the layers
    /// and once for the absolute layers: every group twice on a frame
    /// layered whole, and on a structural frame every group once for the
    /// absolute layers and, for the layers, every group but those it kept
    /// whole ([`Self::groups_kept`]); on a frame layered from what changed,
    /// the groups with work (a seed, a changed container entry) and the
    /// groups whose base they may have moved, however many groups the
    /// window holds, and every group once more on the first such frame
    /// after a cut with a changed container entry (the container chain's
    /// walk).
    pub groups_visited: u32,
    /// Container groups' entries a structural frame carried from the last
    /// (their offsets kept, a seed only if their footprint or profile
    /// changed): the work a frame that rebuilt its groups did not redo. 0
    /// on a frame that layered every group whole.
    pub entries_carried: u32,
    /// Container groups a structural frame kept whole from the last cut,
    /// unvisited: their entries the same, their runs clean and no child's
    /// entry changed (F-764 A2). A cut's visits ([`Self::groups_visited`])
    /// and its kept groups sum to a fresh build's visits. 0 on a frame that
    /// layered every group whole.
    pub groups_kept: u32,
    /// The layering's fallbacks to layering whole: the frame layered every
    /// group whole (a reset, or more footprints vacated or groups left than
    /// it checks one by one), layered without the store's list of reshaped runs, or
    /// layered a group of more than 64 entries whole (a quarter of its
    /// entries changed, a run left it on a cut, or a change that cascaded
    /// past a quarter of its entries). 0 on a frame whose changes were few.
    pub layer_fallbacks: u32,
    /// Queries of a container group's bounds tree for the earlier entries
    /// an entry may sit above: at most one a stretch of entries in a pass
    /// over a whole group (a segment's runs, or child groups in a row,
    /// share one; none when the stretch misses every earlier entry), one
    /// an entry in a pass over the changed ones.
    pub layer_queries: u32,
    /// The structural change was patched into the last cut in the store's
    /// windows (a press's: runs that moved row, as many as before, F-771
    /// step 4a): the groups outside them kept, unvisited unless a change
    /// reached them.
    pub cut_patched: bool,
    /// The structural change cut the painter list again: why it was not
    /// patched. `None` on a frame with no structural change, and on one
    /// patched.
    pub cut_fallback: Option<CutFallback>,
    /// Container groups a patched cut moved to another index, or whose
    /// entries it moved, and fixed in place: those between windows whose
    /// shifts (groups and entries opened or closed) do not cancel. 0 on a
    /// frame not patched.
    pub groups_moved: u32,
    /// Nanoseconds preparing the draws: the painter list brought up to
    /// date (a re-sort and a walk after a structural change), the layers,
    /// the damage gathered and the draw lists (a build waiting since a frame
    /// drawn in damaged rects included). Only with the `metrics` feature; 0
    /// without.
    pub draw_list_ns: u64,
    /// Nanoseconds of the whole encode: [`Self::draw_list_ns`], the order
    /// ring's write and the passes' recording (not the uploads, the staged
    /// copies or the submit). Only with the `metrics` feature; 0 without.
    pub encode_ns: u64,
    /// Nanoseconds of the submit: the command buffer finished and handed
    /// to the queue with the staged copies'. Only with the `metrics`
    /// feature; 0 without, and on a frame that submits nothing.
    pub submit_ns: u64,
}

/// Every counter of a window, cumulative.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    /// The route its slabs are on.
    pub route: Option<UploadRoute>,
    /// Frames submitted.
    pub frames: u64,
    /// Uploads.
    pub upload: UploadStats,
    /// The store.
    pub store: StoreStats,
    /// The encode: layers, lists, the order ring and barriers.
    pub encode: EncodeStats,
    /// The damage of the frames drawn with `render`.
    pub damage: DamageStats,
    /// Resync requests: overflowed deltas, upload waits past their bound,
    /// a loss of the slabs' contents, and each apply while that loss waits
    /// for its FULL delta.
    pub resync_requests: u64,
    /// Local rows past the row table, and parent chains cut at the depth
    /// limit.
    pub row_errors: u64,
    /// Row writes or removals dropped because their `PropId` generation was
    /// older than (or removed at) the slot's current generation.
    pub stale_row_writes: u64,
    /// Frames [`WindowRenderer::read_gpu_times`] read that gave no
    /// reading: a timestamp of 0, or an end not after its begin.
    pub invalid_gpu_times: u64,
    /// The window's waits for the device's maintain lock (its submits and
    /// polls); other windows count their own.
    pub lock: LockWaits,
    /// The glyph slots: assignments, what they show, and the atlas lock.
    pub glyphs: GlyphStats,
}

/// Whose timestamps a frame's pass writes.
enum PassTiming<'a> {
    /// The window's own timer's, when it has one.
    Own,
    /// The caller's, or none.
    External(Option<wgpu::RenderPassTimestampWrites<'a>>),
}

/// The window's bind groups over its slabs as they are now, and the
/// device's glyph heap.
fn groups_for(shared: &DeviceShared, uploader: &Uploader) -> Groups {
    Groups {
        main: main_group(shared, uploader),
        slotted: slotted_group(shared, uploader),
        series: uploader
            .has_slab(SlabId::SeriesDraws)
            .then(|| series_group(shared, uploader)),
        emitter: None,
        #[cfg(any(test, feature = "testing"))]
        series_bound: series_buffers(shared, uploader),
    }
}

/// The slabs the series group binds for series draws: their records, and
/// the ranges' points and headers, each once the window has made it (all
/// three are lazy; `None` until then). The group is made again when a slab
/// is made or grows.
fn series_slabs(uploader: &Uploader) -> [Option<SlabId>; 3] {
    [SlabId::SeriesDraws, SlabId::Points, SlabId::RangeHeaders]
        .map(|slab| uploader.has_slab(slab).then_some(slab))
}

/// The buffers the series group binds for series draws, from
/// [`series_slabs`]: `None` until the series-draw slab is made (a window
/// with no chart makes neither the group nor its stand-in buffer). Once it
/// is made, a range slab not made yet is bound as the device's zeroed
/// stand-in ([`crate::kinds::Kinds::stand_in`]), so every index reads
/// zeros: a range that is not live reads as no points.
fn series_buffers_of<'a>(
    shared: &'a DeviceShared,
    uploader: &'a Uploader,
    [draws, points, headers]: [Option<SlabId>; 3],
) -> Option<[&'a wgpu::Buffer; 3]> {
    let draws = draws?;
    let range = |slab: Option<SlabId>| match slab {
        Some(slab) => uploader.buffer(slab),
        None => shared.kinds.stand_in(shared.device()),
    };
    Some([uploader.buffer(draws), range(points), range(headers)])
}

/// The buffers the series group binds for series draws (test builds).
#[cfg(any(test, feature = "testing"))]
fn series_buffers(shared: &DeviceShared, uploader: &Uploader) -> Option<[wgpu::Buffer; 3]> {
    series_buffers_of(shared, uploader, series_slabs(uploader)).map(|b| b.map(Clone::clone))
}

/// Make the slotted group again over the slabs as they are now.
fn rebind_slotted(shared: &DeviceShared, uploader: &Uploader, groups: &mut Groups) {
    groups.slotted = slotted_group(shared, uploader);
}

/// Make the series group again over the slabs as they are now, or drop it
/// before the series-draw slab is made.
fn rebind_series(shared: &DeviceShared, uploader: &Uploader, groups: &mut Groups) {
    groups.series = uploader
        .has_slab(SlabId::SeriesDraws)
        .then(|| series_group(shared, uploader));
    #[cfg(any(test, feature = "testing"))]
    {
        groups.series_bound = series_buffers(shared, uploader);
    }
}

/// A slab's whole buffer at `binding`.
fn slab_entry(uploader: &Uploader, binding: u32, slab: SlabId) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: uploader.buffer(slab).as_entire_binding(),
    }
}

/// The main group ([`kui_records::bindings::GROUP`]) over the slabs as
/// they are now.
fn main_group(shared: &DeviceShared, uploader: &Uploader) -> wgpu::BindGroup {
    let _wgpu = AllocRegion::Wgpu.enter();
    let entry = |binding, slab| slab_entry(uploader, binding, slab);
    shared
        .device()
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui window"),
            layout: &shared.kinds.layout,
            entries: &[
                entry(kui_records::bindings::GLOBALS, SlabId::Globals),
                entry(kui_records::bindings::ROWS, SlabId::Rows),
                entry(kui_records::bindings::PALETTE, SlabId::Palette),
                entry(kui_records::bindings::QUADS, SlabId::Quads),
                entry(kui_records::bindings::LINES, SlabId::Lines),
                entry(kui_records::bindings::DASHES, SlabId::Dashes),
                entry(kui_records::bindings::ORDER, SlabId::Order),
            ],
        })
}

/// The slotted group ([`kui_records::bindings::SLOTTED_GROUP`]) over the
/// glyph and slot slabs as they are now, and the device's glyph heap.
fn slotted_group(shared: &DeviceShared, uploader: &Uploader) -> wgpu::BindGroup {
    let _wgpu = AllocRegion::Wgpu.enter();
    let entry = |binding, slab| slab_entry(uploader, binding, slab);
    shared
        .device()
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui slotted"),
            layout: &shared.kinds.slotted,
            entries: &[
                entry(kui_records::bindings::GLYPHS, SlabId::Glyphs),
                entry(kui_records::bindings::SLOTS, SlabId::Slots),
                wgpu::BindGroupEntry {
                    binding: kui_records::bindings::GLYPH_HEAP,
                    resource: shared.atlas.heap().as_entire_binding(),
                },
            ],
        })
}

/// The series group ([`kui_records::bindings::SERIES_GROUP`]) over the
/// series-draw slab and the range slabs (or the zeroed stand-in).
fn series_group(shared: &DeviceShared, uploader: &Uploader) -> wgpu::BindGroup {
    let _wgpu = AllocRegion::Wgpu.enter();
    let [draws, points, headers] = series_buffers_of(shared, uploader, series_slabs(uploader))
        .expect("series_group requires SlabId::SeriesDraws");
    let series = |binding, buffer| wgpu::BindGroupEntry {
        binding,
        resource: wgpu::Buffer::as_entire_binding(buffer),
    };
    shared
        .device()
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui series"),
            layout: &shared.kinds.series_layout,
            entries: &[
                series(kui_records::bindings::SERIES_DRAWS, draws),
                series(kui_records::bindings::SERIES_POINTS, points),
                series(kui_records::bindings::SERIES_HEADERS, headers),
            ],
        })
}

/// The overlay-band emitter group ([`kui_records::bindings::emitter::GROUP`])
/// over the window's globals, rows, palette, emitter records, and planned-time
/// uniform.
fn emitter_group(shared: &DeviceShared, uploader: &Uploader) -> wgpu::BindGroup {
    let _wgpu = AllocRegion::Wgpu.enter();
    let entry = |binding, slab| slab_entry(uploader, binding, slab);
    shared
        .device()
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui emitter"),
            layout: &shared.kinds.emitter_layout,
            entries: &[
                entry(kui_records::bindings::emitter::GLOBALS, SlabId::Globals),
                entry(kui_records::bindings::emitter::ROWS, SlabId::Rows),
                entry(kui_records::bindings::emitter::PALETTE, SlabId::Palette),
                entry(kui_records::bindings::emitter::EMITTERS, SlabId::Emitters),
                entry(kui_records::bindings::emitter::TIME, SlabId::EmitterGlobals),
            ],
        })
}

/// Ensure the lazy overlay-band emitter slabs and bind group exist on the GPU.
/// Called only on a window's first emitter write.
#[cold]
#[inline(never)]
fn ensure_emitter_gpu(shared: &DeviceShared, uploader: &mut Uploader, groups: &mut Groups) {
    let device = shared.device();
    let mut created = uploader.ensure_slab(device, SlabId::Emitters);
    created |= uploader.ensure_slab(device, SlabId::EmitterGlobals);
    if created || groups.emitter.is_none() {
        groups.emitter = Some(emitter_group(shared, uploader));
    }
}

/// Grow the overlay-band emitter slab before writing records, copying live
/// retained records and rebuilding `groups.emitter`. Returns whether it grew.
#[cold]
#[inline(never)]
fn grow_emitter_slab(
    shared: &DeviceShared,
    uploader: &mut Uploader,
    groups: &mut Groups,
    grow: Option<Grow>,
) -> bool {
    let Some(grow) = grow else {
        return false;
    };
    uploader.grow(
        shared,
        SlabId::Emitters,
        u64::from(grow.records) * EMITTER_RECORD_SIZE,
        u64::from(grow.keep) * EMITTER_RECORD_SIZE,
    );
    groups.emitter = Some(emitter_group(shared, uploader));
    true
}

/// Build the initial GPU slab descriptors for a window.
fn window_slab_specs(
    config: &WindowConfig,
    initial_kinds: [u32; DRAWN.len()],
    ring_instances: u32,
    initial_emitters: u32,
) -> [SlabSpec; crate::upload::SLABS] {
    let storage = wgpu::BufferUsages::STORAGE;
    // A kind's slab is the source of its growth's copy.
    let kind_storage = storage | wgpu::BufferUsages::COPY_SRC;
    [
        SlabSpec {
            label: "kui globals",
            size: size_of::<FrameGlobals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM,
            lazy: false,
        },
        SlabSpec {
            label: "kui rows",
            size: u64::from(config.max_rows.max(1)) * size_of::<RowResolved>() as u64,
            usage: storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui palette",
            size: PALETTE_SLOTS * size_of::<PaletteEntry>() as u64,
            usage: storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui quads",
            size: u64::from(initial_kinds[0]) * RECORD_SIZES[0],
            usage: kind_storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui lines",
            size: u64::from(initial_kinds[1]) * RECORD_SIZES[1],
            usage: kind_storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui dashes",
            size: DASH_TABLE_BYTES,
            usage: storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui order ring",
            size: Encoder::ring_bytes(ring_instances),
            usage: storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui glyphs",
            size: u64::from(initial_kinds[2]) * RECORD_SIZES[2],
            usage: kind_storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui slot table",
            size: SlotTable::BYTES,
            usage: storage,
            lazy: false,
        },
        SlabSpec {
            label: "kui emitters",
            size: u64::from(initial_emitters) * EMITTER_RECORD_SIZE,
            usage: kind_storage,
            lazy: true,
        },
        SlabSpec {
            label: "kui emitter globals",
            size: size_of::<EmitterGlobals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM,
            lazy: true,
        },
        SlabSpec {
            label: "kui range points",
            size: u64::from(crate::store::FIRST_POINTS) * crate::store::POINT_BYTES,
            usage: kind_storage,
            lazy: true,
        },
        SlabSpec {
            label: "kui range headers",
            size: u64::from(crate::store::FIRST_HEADERS) * crate::store::HEADER_BYTES,
            usage: kind_storage,
            lazy: true,
        },
        SlabSpec {
            label: "kui series draws",
            size: u64::from(initial_kinds[3]) * RECORD_SIZES[3],
            usage: kind_storage,
            lazy: true,
        },
    ]
}

/// Cold grow + upload path for overlay-band emitter records. Never called on
/// non-band windows.
#[cold]
#[inline(never)]
fn apply_band_emitters(
    shared: &DeviceShared,
    uploader: &mut Uploader,
    store: &mut Store,
    groups: &mut Groups,
    delta: &FrameDelta,
    frame: Frame,
    report: &mut ApplyReport,
) {
    let grow = store.take_emitter_grow();
    let (emitters, emitters_stale) = store.take_placed_emitters();
    if grow.is_none() && emitters == 0 {
        return;
    }
    ensure_emitter_gpu(shared, uploader, groups);
    if grow_emitter_slab(shared, uploader, groups, grow) {
        report.in_place = true;
    }
    if emitters == 0 {
        return;
    }
    let mut write = |filter, fresh_route: bool| {
        let pass =
            |sink: &mut dyn crate::upload::Sink| store.write_emitters(delta, filter, frame, sink);
        if fresh_route {
            uploader.batch_fresh(shared, SlabId::Emitters, pass)
        } else {
            uploader.batch(shared, SlabId::Emitters, pass)
        }
    };
    report.record_bytes += if report.in_place {
        write(Filter::All, false)
    } else {
        let mut bytes = write(Filter::Fresh, true);
        if emitters_stale > 0 {
            bytes += write(Filter::Stale, false);
        }
        bytes
    };
}

/// The kind in `slot`'s transient records, when its slab's copy is behind.
#[inline]
fn upload_transient(
    shared: &DeviceShared,
    uploader: &mut Uploader,
    store: &mut Store,
    slot: usize,
    report: &mut ApplyReport,
) {
    if let Some((offset, bytes)) = store.take_transient(slot) {
        report.transient_bytes += bytes.len() as u64;
        uploader.batch(shared, KIND_SLABS[slot], |sink| sink.write(offset, bytes));
    }
}

/// The range part of an apply, at one test: whether the window holds a
/// chart ([`Store::chart`]) or the delta writes or frees a range, the most
/// range header bytes the apply writes, and its range frees and writes
/// (each may free a block, as segments' frees and removals do). A window
/// with no chart pays the one branch.
#[inline]
fn range_plan(store: &Store, delta: &FrameDelta) -> (bool, u64, usize) {
    if store.chart() || delta.has_range_changes() {
        let changes = delta.freed_ranges().len() + delta.ranges().len();
        (true, store.range_header_bound(delta), changes)
    } else {
        (false, 0, 0)
    }
}

/// The palette writes' bytes, for an apply's staging bound.
#[inline]
fn palette_bytes(delta: &FrameDelta) -> u64 {
    delta
        .palette_writes()
        .iter()
        .map(|write| size_of_val(delta.palette_entries(write)) as u64)
        .sum()
}

/// The apply and upload path for series ranges, out of line: never called
/// on windows that write no range. Points go to their blocks (a fresh
/// block in place, a block a submission may read through the frame's
/// route), headers through the frame's route. A points or headers slab
/// made or grown is bound again in the slotted group; one made by this
/// frame is made at the size the frame's ranges need, with no growth after
/// it. Their bytes count in [`ApplyReport::range_bytes`].
#[inline(never)]
fn apply_ranges(
    shared: &DeviceShared,
    uploader: &mut Uploader,
    store: &mut Store,
    groups: &mut Groups,
    delta: &FrameDelta,
    frame: Frame,
    report: &mut ApplyReport,
) {
    if delta.has_range_changes() {
        store.apply_ranges(delta, frame);
    }
    let Some(ranges) = store.ranges_mut() else {
        return;
    };
    let (points_grow, headers_grow) = ranges.take_grows();
    if !ranges.has_writes() && points_grow.is_none() && headers_grow.is_none() {
        return;
    }
    let device = shared.device();
    let points_bytes = |grow: Grow| u64::from(grow.records) * crate::store::POINT_BYTES;
    let headers_bytes = |grow: Grow| u64::from(grow.records) * crate::store::HEADER_BYTES;
    // A slab made now holds what the frame's growth asks: it has nothing to
    // keep, so no growth (a wait and a copy) follows.
    let made_points =
        uploader.ensure_slab_of(device, SlabId::Points, points_grow.map_or(0, points_bytes));
    let made_headers = uploader.ensure_slab_of(
        device,
        SlabId::RangeHeaders,
        headers_grow.map_or(0, headers_bytes),
    );
    let mut rebind = made_points || made_headers;
    if let Some(grow) = points_grow
        && !made_points
    {
        uploader.grow(
            shared,
            SlabId::Points,
            points_bytes(grow),
            u64::from(grow.keep) * crate::store::POINT_BYTES,
        );
        report.in_place = true;
        rebind = true;
    }
    if let Some(grow) = headers_grow
        && !made_headers
    {
        uploader.grow(
            shared,
            SlabId::RangeHeaders,
            headers_bytes(grow),
            u64::from(grow.keep) * crate::store::HEADER_BYTES,
        );
        report.in_place = true;
        rebind = true;
    }
    // Until the series-draw slab is made no series bind group exists: a
    // range slab made or grown changes nothing in it, and the series-draw
    // slab's making creates the series group over the range slabs made
    // before it.
    if rebind && uploader.has_slab(SlabId::SeriesDraws) {
        // The group names the slabs it was made over: series draws read
        // the new ones only through a group made again.
        rebind_series(shared, uploader, groups);
    }
    let stale = ranges.has_stale(frame);
    let mut points = |filter, fresh_route: bool| {
        let pass = |sink: &mut dyn Sink| ranges.write_points(delta, filter, frame, sink);
        if fresh_route {
            uploader.batch_fresh(shared, SlabId::Points, pass)
        } else {
            uploader.batch(shared, SlabId::Points, pass)
        }
    };
    report.range_bytes += if report.in_place {
        points(Filter::All, false)
    } else {
        let mut bytes = points(Filter::Fresh, true);
        if stale {
            bytes += points(Filter::Stale, false);
        }
        bytes
    };
    report.range_bytes += uploader.batch(shared, SlabId::RangeHeaders, |sink| {
        ranges.write_headers(sink)
    });
    ranges.written();
}

/// The window's emitter uniform and 60 s ambient-rebase writes owed for the
/// current frame.
struct EmitterFramePlan {
    planned_ns: u64,
    rebase_bytes: u64,
    globals: Option<EmitterGlobals>,
}

impl EmitterFramePlan {
    const EMPTY: Self = Self {
        planned_ns: 0,
        rebase_bytes: 0,
        globals: None,
    };

    const fn has_work(&self) -> bool {
        self.rebase_bytes > 0 || self.globals.is_some()
    }

    const fn bound(&self) -> u64 {
        self.rebase_bytes
            + if self.globals.is_some() {
                size_of::<EmitterGlobals>() as u64
            } else {
                0
            }
    }

    #[cold]
    #[inline(never)]
    fn apply(
        self,
        shared: &DeviceShared,
        uploader: &mut Uploader,
        store: &mut Store,
        band: Option<&mut BandState>,
    ) {
        if self.rebase_bytes > 0 {
            uploader.batch(shared, SlabId::Emitters, |sink| {
                store.rebase_ambient_emitters(self.planned_ns, sink);
            });
        }
        if let Some(wanted) = self.globals {
            uploader.batch(shared, SlabId::EmitterGlobals, |sink| {
                sink.write(0, bytemuck::bytes_of(&wanted));
            });
            if let Some(band) = band {
                band.emitter_globals = Some(wanted);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn emitter_frame_plan(
    store: &Store,
    band: Option<&BandState>,
    planned_ns: u64,
    tick: EmitterTick,
) -> EmitterFramePlan {
    if !tick.any_drawing && !tick.needs_rebase {
        return EmitterFramePlan::EMPTY;
    }
    let wanted = EmitterGlobals::for_planned_time_ns(planned_ns);
    let current = band.and_then(|b| b.emitter_globals);
    EmitterFramePlan {
        planned_ns,
        rebase_bytes: if tick.needs_rebase {
            store.count_ambient_rebases(planned_ns) * EMITTER_RECORD_SIZE
        } else {
            0
        },
        globals: (tick.any_drawing && current != Some(wanted)).then_some(wanted),
    }
}

/// Grow the kinds' slabs the frame's placement asked for, before any
/// record is written: each larger slab takes the old one's retained
/// records, and the group that holds it is made again to name it. A lazy
/// slab not made yet (series draws, before a window's first) is made at
/// the size the store asks (the frame's, with room to spare): it has
/// nothing to keep, so no wait and no copy. Whether any was made or grew.
fn grow_kind_slabs(
    shared: &DeviceShared,
    uploader: &mut Uploader,
    groups: &mut Groups,
    grows: &[Option<Grow>],
) -> bool {
    let mut kinds = KindSet::EMPTY;
    for (slot, grow) in grows.iter().enumerate() {
        if let Some(grow) = grow {
            let size = u64::from(grow.records) * RECORD_SIZES[slot];
            if uploader.ensure_slab_of(shared.device(), KIND_SLABS[slot], size) {
                debug_assert_eq!(grow.keep, 0, "a slab made now keeps no record");
            } else {
                uploader.grow(
                    shared,
                    KIND_SLABS[slot],
                    size,
                    u64::from(grow.keep) * RECORD_SIZES[slot],
                );
            }
            kinds.insert(slot);
        }
    }
    if kinds.is_empty() {
        return false;
    }
    if !kinds.without(SLOTTED).is_empty() {
        groups.main = main_group(shared, uploader);
    }
    let mut series_only = KindSet::EMPTY;
    series_only.insert(SERIES as usize);
    if kinds.contains(SERIES as usize) {
        rebind_series(shared, uploader, groups);
    }
    if !kinds.intersection(SLOTTED).without(series_only).is_empty() {
        rebind_slotted(shared, uploader, groups);
    }
    true
}

/// What a damaged frame draws over a picture still current: the rects
/// the frame damaged, or nothing when it damaged none. Sets the report's
/// outcome, and counts the frame full when its damage cannot be drawn in
/// rects (the report keeps [`Outcome::Full`]).
fn damage_outcome(
    lists: &mut Encoder,
    store: &Store,
    rows: &Rows,
    size: (u32, u32),
    report: &mut FrameReport,
) {
    let full = match lists.gather(store, rows, size) {
        Gathered::Rects if lists.damage_rects().is_empty() => {
            report.outcome = Outcome::IdenticalComposite;
            report.full_reason = None;
            return;
        }
        Gathered::Rects => match lists.damage_lists(store.painter(), rows) {
            Ok(()) => {
                report.outcome = Outcome::Damaged(lists.damage_rects().len() as u32);
                report.damage_pixels = lists.damage_pixels();
                report.full_reason = None;
                return;
            }
            Err(full) => full,
        },
        Gathered::Full(full) => full,
    };
    report.full_reason = Some(match full {
        Full::Large => FullReason::DamageLarge,
        Full::Overflow => FullReason::DamageOverflow,
        Full::Unbounded => FullReason::DamageUnbounded,
    });
    lists.count_full(Some(full));
}

/// Once the frame's outcome is known: the lists built when a frame drawn
/// whole (`whole`) reads them and they wait for a build, and where the
/// order list's bytes go: a rebuilt list's region, or a patched one's
/// rewritten slots. When the lists passed a ring region, the frame is a
/// transition frame: the GPU is waited for, the ring replaced by a larger
/// one (it keeps nothing: the lists are written whole), the bind group
/// made again and the lists built into it.
fn finish_lists(
    shared: &DeviceShared,
    uploader: &mut Uploader,
    groups: &mut Groups,
    lists: &mut Encoder,
    store: &Store,
    prepared: &mut Prepared,
    whole: bool,
) -> Option<RingWrite> {
    lists.build_stale(whole, prepared, store.painter(), store.full_entries());
    if let Some(region) = lists.take_ring_growth() {
        let bytes = Encoder::ring_bytes(region);
        uploader.grow(shared, SlabId::Order, bytes, 0);
        if uploader.buffer(SlabId::Order).size() >= bytes {
            groups.main = main_group(shared, uploader);
            lists.ring_grown(region, store.painter(), store.full_entries());
        }
    }
    if prepared.rebuilt {
        lists.ring_write(uploader.fence())
    } else if prepared.patched {
        lists.patch_write(uploader.fence())
    } else {
        None
    }
}

/// How [`WindowRenderer::draw`] draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Draw {
    /// Everything (`render_full`): the picture is not one to damage from.
    Full,
    /// What changed since the last picture (`render`).
    Damaged,
}

/// Initial reservation for overlay-band direct draw items (sized to cover the
/// typical active overlay/effect count without growing on steady frames;
/// allocated lazily only when a window mounts an overlay segment).
const BAND_ITEMS_RESERVE: usize = 256;

/// Overlay-band state owned by [`WindowRenderer`].
///
/// The four flags are `Cell`s, not atomics: [`WindowRenderer::composite`]
/// sets them through `&self`, and a window is `Send` but never `Sync` (see
/// `device.rs`: it lives on one render thread and is never shared), so a
/// composite's steady frame pays plain stores (R4-4ab M6).
struct BandState {
    /// Active overlay-band direct draw items (in painter's order), encoded
    /// into the composite pass directly after the retained target.
    items: Vec<Item>,
    /// Whether the overlay band needs a composite present: either active band
    /// draws changed since the last composite, or the band became empty after
    /// a previous composite drew band pixels (one clean present clears them).
    dirty: Cell<bool>,
    /// Whether the last [`WindowRenderer::composite`] encoded active
    /// overlay-band draws onto the drawable.
    drawn_last: Cell<bool>,
    /// Whether a [`WindowRenderer::composite`] encoded overlay-band draws from
    /// this window's slabs whose submission has not yet been noted via
    /// [`WindowRenderer::note_band_submission`].
    encoded: Cell<bool>,
    /// Planned timestamp used by the last `update_band` pass.
    last_planned_ns: Option<u64>,
    /// Whether `items` currently contains at least one emitter draw.
    has_emitter_items: bool,
    /// Last [`EmitterGlobals`] uniform uploaded to [`SlabId::EmitterGlobals`].
    emitter_globals: Option<EmitterGlobals>,
    /// The modal dim the last delta that carried one set: the composite
    /// draws with it. A zero amount keeps no modal, so a modal changing
    /// under no dim owes nothing. Kept here, with the band, because a modal pop-up is
    /// a band root; a dim with no band yet makes the band state.
    dim: BaseDim,
    /// `dim` changed since the last present composite: the band needs one
    /// even with nothing else changed.
    dim_owed: Cell<bool>,
    /// How many of `items`, from the first, lie under the modal.
    dimmed: usize,
}

impl BandState {
    fn new(max_runs: u32) -> Self {
        Self {
            items: Vec::with_capacity((max_runs as usize).min(BAND_ITEMS_RESERVE)),
            dirty: Cell::new(false),
            drawn_last: Cell::new(false),
            encoded: Cell::new(false),
            last_planned_ns: None,
            has_emitter_items: false,
            emitter_globals: None,
            dim: BaseDim::default(),
            dim_owed: Cell::new(false),
            dimmed: 0,
        }
    }

    /// The modal's first segment, while a dim is up.
    fn modal(&self) -> Option<kui_records::SegmentId> {
        (self.dim.amount > 0.0).then_some(self.dim.modal).flatten()
    }
}

/// What the last palette write to [`WindowConfig::clear_slot`] did
/// (`F-350`), until it is taken.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ClearSlotEvent {
    /// The clear colour changed to this opaque entry, as sRGB bytes.
    Changed(kui_types::Color),
    /// A release build kept the clear colour: the entry written was not
    /// opaque.
    NonOpaque { slot: u16, alpha: f32 },
}

/// One window's renderer.
pub struct WindowRenderer {
    shared: Arc<DeviceShared>,
    config: WindowConfig,
    uploader: Uploader,
    store: Store,
    rows: Rows,
    encoder: Encoder,
    groups: Groups,
    /// The glyph slots' shadow and the writes it owes the slot table.
    slots: SlotTable,
    /// The window counts its glyph records' draws (`GlyphStats::stale`).
    #[cfg(any(feature = "testing", feature = "metrics"))]
    count_glyphs: bool,
    globals: Option<FrameGlobals>,
    timer: Option<GpuTimer>,
    /// The next frame's number.
    frame: u64,
    frame_begun: bool,
    lost: bool,
    /// The dash table is in its slab.
    dashes_written: bool,
    /// The picture the last frame left: its target's identity and size,
    /// when it is whole and current (`render` damages from it).
    picture: Option<(u64, (u32, u32))>,
    /// A change since the last frame damages everything.
    whole_next: bool,
    /// Cold overlay-band state, allocated lazily on the first `Layer::Overlay`
    /// segment so non-band windows incur zero atomic ops or vector allocations.
    band: Option<Box<BandState>>,
    /// Planned presentation timestamp (nanoseconds) read from
    /// [`FrameDelta::target`] (or [`Self::note_replanned_target`]) and
    /// evaluated by closed-form overlay-band emitters; stored inline so
    /// non-band windows never allocate `BandState`.
    planned_time_ns: u64,
    /// The last palette write to the clear slot, until it is taken.
    clear_slot_event: Option<ClearSlotEvent>,
}

impl std::fmt::Debug for WindowRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowRenderer")
            .field("route", &self.uploader.route())
            .field("frame", &self.frame)
            .finish_non_exhaustive()
    }
}

impl WindowRenderer {
    /// A window on `shared` with the capacities of `config`.
    pub fn new(shared: &Arc<DeviceShared>, mut config: WindowConfig) -> Self {
        let _own = AllocRegion::Own.enter();
        // The clear colour at f32 once: a full redraw's clear and a damaged
        // rect's fill (the globals) then start from the same value.
        let clear = config.clear;
        config.clear = wgpu::Color {
            r: f64::from(clear.r as f32),
            g: f64::from(clear.g as f32),
            b: f64::from(clear.b as f32),
            a: f64::from(clear.a as f32),
        };
        let device = shared.device();
        let transient = config.transient_records.min(MAX_RECORDS / 2);
        let limits = device.limits();
        let binding = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let max_records: [u32; DRAWN.len()] = std::array::from_fn(|slot| {
            (binding / RECORD_SIZES[slot]).min(u64::from(MAX_RECORDS)) as u32
        });
        let initial =
            |records: u32, slot: usize| (records.max(1) + transient).min(max_records[slot]);
        let initial_kinds = [
            initial(config.max_quads, 0),
            initial(config.max_lines, 1),
            initial(config.max_glyphs, 2),
            // Series draws: lazy, made at the first frame's size.
            1,
        ];
        let max_emitters =
            ((binding / EMITTER_RECORD_SIZE).min(u64::from(MAX_RECORDS)) as u32).max(1);
        let initial_emitters = INITIAL_EMITTERS.min(max_emitters);
        // The order ring's three regions, each up to what the binding holds
        // beside the damage areas.
        let damage_slots = DAMAGE_AREAS as u64 * u64::from(DAMAGE_SLOTS);
        let ring_most = ((binding / 4).saturating_sub(damage_slots) / RING_REGIONS as u64)
            .min(u64::from(MAX_RECORDS) * 2) as u32;
        let ring_instances = RING_START.min(ring_most);
        let specs = window_slab_specs(&config, initial_kinds, ring_instances, initial_emitters);
        config.scale = valid_scale(config.scale);
        let uploader = Uploader::new(device, shared.route(), &specs, config.staging_region_bytes);
        let groups = groups_for(shared, &uploader);
        let timer = (config.gpu_timing_frames > 0)
            .then_some(shared.timestamp_period())
            .flatten()
            .map(|period| GpuTimer::new(device, config.gpu_timing_frames, period));
        Self {
            shared: Arc::clone(shared),
            config,
            uploader,
            store: Store::new(StoreConfig {
                records: [
                    config.max_quads.max(1),
                    config.max_lines.max(1),
                    config.max_glyphs.max(1),
                    0,
                ],
                transient,
                segments: config.max_segments,
                runs: config.max_runs,
                max_rows: config.max_rows,
                budget_bytes: config.budget_bytes,
                pending: config.max_pending_frees.max(1) as usize,
                max_records,
                emitters: initial_emitters,
                max_emitters,
            }),
            rows: Rows::new(config.max_rows.max(1)),
            encoder: Encoder::new(
                ring_instances,
                ring_most,
                config.max_rows.max(1),
                config.max_runs,
            ),
            groups,
            slots: SlotTable::new(shared.atlas.keys()),
            #[cfg(any(feature = "testing", feature = "metrics"))]
            count_glyphs: false,
            globals: None,
            timer,
            frame: 1,
            frame_begun: false,
            lost: false,
            dashes_written: false,
            picture: None,
            whole_next: true,
            band: None,
            planned_time_ns: 0,
            clear_slot_event: None,
        }
    }

    /// The colour a full redraw clears to now (linear, premultiplied).
    #[cfg(test)]
    pub(crate) const fn clear_color(&self) -> wgpu::Color {
        self.config.clear
    }

    /// The clear colour a palette write to [`WindowConfig::clear_slot`]
    /// changed to since the last call, as sRGB bytes (`F-350`): the window
    /// gives its native background the same colour.
    pub fn take_clear_color_changed(&mut self) -> Option<kui_types::Color> {
        match self.clear_slot_event {
            Some(ClearSlotEvent::Changed(color)) => {
                self.clear_slot_event = None;
                Some(color)
            }
            _ => None,
        }
    }

    /// The slot and alpha of a translucent entry written to
    /// [`WindowConfig::clear_slot`] since the last call, which a release
    /// build kept out of the clear colour (`F-350`).
    pub fn take_clear_slot_non_opaque(&mut self) -> Option<(u16, f32)> {
        match self.clear_slot_event {
            Some(ClearSlotEvent::NonOpaque { slot, alpha }) => {
                self.clear_slot_event = None;
                Some((slot, alpha))
            }
            _ => None,
        }
    }

    /// The route this window's slabs are on.
    pub fn route(&self) -> UploadRoute {
        self.uploader.route()
    }

    /// Whether pass timestamps are recorded.
    pub fn has_gpu_timing(&self) -> bool {
        self.timer.is_some()
    }

    /// Device pixels per root unit from the next frame on: a glyph run
    /// whose row maps by this scale and a translation draws its rasters
    /// texel for pixel, and any other takes the glyph kind's transformed
    /// path. A change redraws everything. A scale that is not finite and
    /// positive is taken as 1.
    pub fn set_scale(&mut self, scale: f32) {
        self.config.scale = valid_scale(scale);
    }

    /// Whether glyph rasters this window's slots wait for landed since its
    /// last apply: the next [`Self::apply`], even of an empty delta, shows
    /// them, and its [`Self::render`] draws them (a landing frame). No
    /// slot waiting: a field read, no atomic.
    pub fn wants_glyph_landing(&self) -> bool {
        self.slots.wants_landing()
    }

    /// Call `waker` when glyph rasters this window's slots wait for land
    /// after the apply that assigned them stopped waiting: once per wait
    /// past a frame, from the raster worker's thread, outside every lock.
    /// The window's owner asks for a frame there (kui-app: a
    /// `WakeReason::PAINT` signal), whose apply lands them. The worker may
    /// call it once more after the window is dropped (it holds the waker
    /// while it calls). False when the window has a waker already (it
    /// keeps that one).
    pub fn set_glyph_waker(&mut self, waker: impl Fn() + Send + Sync + 'static) -> bool {
        self.slots.set_waker(Box::new(waker))
    }

    /// Count the glyph records each apply carries that draw nothing for
    /// their slot, and the glyph runs on the transformed path
    /// ([`GlyphStats::stale`], [`GlyphStats::out_of_range`],
    /// [`GlyphStats::transformed_runs`]): a scan of every delta's glyph
    /// records, for tests and measurement.
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub fn set_count_glyphs(&mut self, count: bool) {
        self.count_glyphs = count;
    }

    /// Start the frame: run the completion check once (later calls in the
    /// same frame return its result). Whether the frame writes in place.
    pub fn begin_frame(&mut self) -> bool {
        let _own = AllocRegion::Own.enter();
        self.begin()
    }

    fn begin(&mut self) -> bool {
        if !self.frame_begun {
            let unnoted = self
                .band
                .as_deref_mut()
                .is_some_and(|b| *b.encoded.get_mut());
            // A composite on a lost device may have submitted nothing
            // (wgpu 31's `Queue::submit` returns `None`), so its host had no
            // index to note.
            debug_assert!(
                !unnoted || self.shared.is_lost(),
                "WindowRenderer::composite drew overlay band items without a matching \
                 WindowRenderer::note_band_submission call before the next frame"
            );
            if unnoted {
                self.fence_unnoted_band();
            }
            self.frame_begun = true;
            let in_place = self.uploader.begin_frame(&self.shared);
            // Read after the poll: a destroyed device reports its loss there.
            if !self.lost && self.shared.is_lost() {
                self.lost = true;
                self.uploader.set_lost();
            }
            return in_place;
        }
        self.uploader.begin_frame(&self.shared)
    }

    /// The release build's answer to a host that composited overlay-band
    /// draws and never noted the submission (a debug build panics in
    /// [`Self::begin`] first): the frame waits for every submission so far,
    /// the composite's included, rather than write in place under it or
    /// retire blocks it may still read ([`UploadStats::unnoted_band_waits`]).
    /// An un-wired host pays a wait a frame; a wired host and a window with
    /// no band never come here.
    #[cold]
    #[inline(never)]
    fn fence_unnoted_band(&mut self) {
        if let Some(band) = self.band.as_deref_mut() {
            *band.encoded.get_mut() = false;
        }
        self.uploader.fence_unnoted(&self.shared);
    }

    /// One zero-timeout completion check on the window's last submission,
    /// outside the frame flow: whether every submission so far is done.
    pub fn poll_completion(&mut self) -> bool {
        let _own = AllocRegion::Own.enter();
        self.uploader.poll_completion(&self.shared)
    }

    /// Record a resync request for an overflowed or post-loss delta without
    /// modifying retained slabs, resetting `frame_begun` so the next frame
    /// still checks device loss even if the caller skips `render`.
    fn apply_resync_only(&mut self, mut report: ApplyReport) -> ApplyReport {
        report.resync_requested = self.store.resync.request();
        self.whole_next = true;
        self.frame_begun = false;
        report
    }

    /// Retire freed blocks and ensure free-queue capacity before applying
    /// `frees` removals/writes.
    #[inline]
    fn retire_for_apply(
        shared: &DeviceShared,
        uploader: &mut Uploader,
        store: &mut Store,
        frees: usize,
    ) -> bool {
        store.retire(uploader.fence());
        if !uploader.in_place() && store.free_room() < frees {
            // Room for the frees: once the GPU is idle they need none.
            uploader.wait_idle(shared);
            store.count_free_queue_wait();
            store.retire(uploader.fence());
        }
        uploader.begin_frame(shared)
    }

    #[allow(
        clippy::inline_always,
        reason = "single-caller helper split from apply to satisfy clippy::too_many_lines"
    )]
    #[inline(always)]
    fn upload_retained_records(
        shared: &DeviceShared,
        uploader: &mut Uploader,
        store: &mut Store,
        delta: &FrameDelta,
        placed: &crate::store::Placed,
        frame: Frame,
    ) -> u64 {
        struct WriteRecords<'a> {
            store: &'a mut Store,
            delta: &'a FrameDelta,
            slot: usize,
            filter: Filter,
            frame: Frame,
        }

        impl WriteBatch for WriteRecords<'_> {
            type Output = u64;

            #[inline]
            fn write<S: Sink>(self, sink: &mut S) -> u64 {
                self.store
                    .write_records(self.delta, self.slot, self.filter, self.frame, sink)
            }
        }

        let mut record_bytes = 0;
        for (slot, &slab) in KIND_SLABS.iter().enumerate() {
            // A kind with no retained records in the delta takes no write
            // batch: a quad-only frame pays nothing for lines.
            if placed.records[slot] > 0 {
                let mut write = |filter, fresh_route: bool| {
                    let batch = WriteRecords {
                        store,
                        delta,
                        slot,
                        filter,
                        frame,
                    };
                    if fresh_route {
                        uploader.batch_fresh_with(shared, slab, batch)
                    } else {
                        uploader.batch_with(shared, slab, batch)
                    }
                };
                record_bytes += if frame.in_place {
                    write(Filter::All, false)
                } else {
                    let mut bytes = write(Filter::Fresh, true);
                    if placed.stale[slot] > 0 {
                        bytes += write(Filter::Stale, false);
                    }
                    bytes
                };
            }
        }
        record_bytes
    }

    #[inline]
    fn reset_for_full(
        store: &mut Store,
        rows: &mut Rows,
        globals: &mut Option<FrameGlobals>,
        dashes_written: &mut bool,
        band: Option<&mut BandState>,
        arena_len: u32,
        frame: Frame,
    ) {
        if store.resync.full(u64::from(arena_len)) {
            // Rebuild the globals and the dash table the loss took (the
            // rows are rewritten whole already).
            *globals = None;
            *dashes_written = false;
            if let Some(band) = band {
                band.emitter_globals = None;
            }
        }
        store.reset(frame);
        rows.reset();
    }

    /// Apply `delta`: its slot reset and assignments (resolved against the
    /// device's glyph atlas, under its lock), rekeys that keep the order,
    /// removals, segment writes, order edits, local rows, palette writes,
    /// then the slot-table entries that changed, in that order. A FULL
    /// delta first drops everything, slots included; an overflowed one only
    /// requests a resync, and so does any other while the slabs' contents
    /// are lost.
    pub fn apply(&mut self, delta: &FrameDelta) -> ApplyReport {
        let _own = AllocRegion::Own.enter();
        let in_place = self.begin();
        let mut report = ApplyReport {
            in_place,
            changed_segments: (delta.segments().len() + delta.removed().len()) as u32,
            ..ApplyReport::default()
        };
        let full = delta.flags.contains(DeltaFlags::FULL);
        if let Some(dim) = delta.riders.base_dim {
            self.take_dim(dim);
        }
        if delta.flags.contains(DeltaFlags::OVERFLOWED) || (self.store.resync.is_lost() && !full) {
            return self.apply_resync_only(report);
        }
        if delta.target.host_ns != 0 {
            self.planned_time_ns = delta.target.host_ns;
        }
        let (rebuild, slot_writes) = self.apply_slots(delta, full);
        // Each waiting slot may land at the apply's end; a slot is written
        // once however it changed.
        let slot_bound =
            u64::from((slot_writes + self.slots.pending()).min(kui_records::GLYPH_SLOTS));
        let Self {
            shared,
            config,
            uploader,
            store,
            rows,
            groups,
            globals,
            dashes_written,
            band,
            planned_time_ns,
            clear_slot_event,
            ..
        } = self;
        if rebuild {
            // The loss took every row: this FULL delta rewrites the table.
            rows.lose();
        }
        let palette = palette_bytes(delta);
        let (ranged, range_bound, range_frees) = range_plan(store, delta);
        let bound = u64::from(delta.arena().len())
            + rows.write_bound(delta, full)
            + palette
            + slot_bound * size_of::<kui_records::SlotEntry>() as u64
            + store.transient_bound()
            + range_bound;
        // Noted only: the first staged batch takes it.
        uploader.reserve(bound);
        let frees = delta.removed().len() + delta.segments().len() + range_frees;
        report.in_place = Self::retire_for_apply(shared, uploader, store, frees);
        let frame = Frame {
            fence: uploader.fence(),
            in_place: report.in_place,
        };
        #[cfg(feature = "metrics")]
        let start = std::time::Instant::now();
        if full {
            Self::reset_for_full(
                store,
                rows,
                globals,
                dashes_written,
                band.as_deref_mut(),
                delta.arena().len(),
                frame,
            );
        }
        let placed = store.apply_structure(delta, frame);
        #[cfg(feature = "metrics")]
        {
            report.structure_ns = start.elapsed().as_nanos() as u64;
        }
        if store.grew() && grow_kind_slabs(shared, uploader, groups, &store.take_grows()) {
            // A growth waited for the GPU and writes in place from here; a
            // slab only made waited for nothing, so a staged frame stays
            // staged.
            report.in_place = uploader.in_place();
        }
        report.record_bytes +=
            Self::upload_retained_records(shared, uploader, store, delta, &placed, frame);
        if store.has_band_state() {
            apply_band_emitters(shared, uploader, store, groups, delta, frame, &mut report);
            // The emitter clock is the delta's planned present time: a host
            // that never writes it leaves every delayed start in the future
            // and re-arms the same past wake each frame (R4-4ab M4).
            debug_assert!(
                delta.target.host_ns != 0 || !store.has_emitters(),
                "a FrameDelta applied while overlay-band emitters live must carry its \
                 planned present time (delta.target.host_ns)"
            );
            if store.emitter_schedule_dirty() {
                store.sync_emitter_schedule(*planned_time_ns, config.scale);
            }
        }
        if ranged {
            apply_ranges(shared, uploader, store, groups, delta, frame, &mut report);
        }
        for slot in 0..CHART_FREE {
            upload_transient(shared, uploader, store, slot, &mut report);
        }
        // The series kind's region holds nothing until the window holds a
        // chart.
        if store.chart() {
            upload_transient(shared, uploader, store, SERIES as usize, &mut report);
        }
        rows.apply(delta);
        if rows.is_pending() && rows.resolve() > 0 {
            report.row_bytes = uploader.batch(shared, SlabId::Rows, |sink| rows.write(sink));
        }
        if palette > 0 {
            report.palette_bytes =
                uploader.batch(shared, SlabId::Palette, |sink| write_palette(delta, sink));
            if let Some(slot) = config.clear_slot {
                follow_clear_slot(delta, slot, &mut config.clear, clear_slot_event);
            }
        }
        #[cfg(any(feature = "testing", feature = "metrics"))]
        if self.count_glyphs {
            let scale = self.config.scale;
            self.slots
                .count_records(delta, scale, |row| rows.resolved(row).copied());
        }
        report.slot_bytes = self.write_slots();
        if self.uploader.take_resync() {
            report.resync_requested = self.store.resync.request();
            self.whole_next = true;
        }
        report
    }

    /// [`Self::apply`]'s slot step, before its uploads: `delta`'s reset and
    /// slot assignments resolved against the atlas, on the CPU, under the
    /// atlas lock (only an apply that assigns or resets slots takes it).
    /// Whether this FULL delta rebuilds lost slab contents (the loss took
    /// the slot table, so the apply writes it whole), and the entries to
    /// write. A FULL delta drops everything, and a palette write may change
    /// any run's colour: each damages the whole picture, as does a slot
    /// write that changes pixels outside the delta's segments
    /// ([`SlotTable::take_whole`], also read after the collect). A key
    /// queued for the raster worker notifies it, after the lock.
    fn apply_slots(&mut self, delta: &FrameDelta, full: bool) -> (bool, u32) {
        let rebuild = full && self.store.resync.is_lost();
        if rebuild {
            self.slots.lose();
        }
        let atlas = &self.shared.atlas;
        let (writes, queued) = self.slots.apply(delta, atlas.keys());
        if queued {
            atlas.work().notify_one();
        }
        self.whole_next |= full || !delta.palette_writes().is_empty() || self.slots.take_whole();
        (rebuild, writes)
    }

    /// [`Self::apply`]'s slot step, after its other uploads. First use
    /// within r: the rasters this apply's new glyphs need had the uploads'
    /// time to land, and what still waits is waited for once
    /// ([`SlotTable::collect`]). Then the entries [`Self::apply_slots`] and
    /// the collect changed go into the slot table. The bytes written.
    fn write_slots(&mut self) -> u64 {
        if self
            .slots
            .collect(self.shared.atlas.keys(), self.config.first_use_wait)
            == 0
        {
            return 0;
        }
        self.whole_next |= self.slots.take_whole();
        let Self {
            shared,
            uploader,
            slots,
            ..
        } = self;
        uploader.batch(shared, SlabId::Slots, |sink| slots.write(sink))
    }

    /// Stage a texture write: its rows take the staging ring whatever the
    /// frame's mode, and one copy into the texture is encoded ahead of the
    /// frame's draws (a `queue.write_texture` on the degraded route).
    /// Whether it was taken; a refused one (larger than a staging region,
    /// malformed, or on a lost device) is counted in `writes_refused`.
    pub fn write_texture(&mut self, write: &TextureWrite<'_>) -> bool {
        let _own = AllocRegion::Own.enter();
        self.begin();
        // No drawn kind samples a texture yet: a write changes no pixel of
        // the picture until one does.
        self.whole_next |= Kinds::SAMPLES_TEXTURES;
        self.uploader.stage_texture(&self.shared, write)
    }

    /// Put `entry` in slot `index`'s place in the GPU slot table, as no
    /// assignment could (a raster larger than any heap, an offset off a
    /// word): the next apply writes it, and an assignment of the slot
    /// replaces it. It holds no atlas entry. For tests of the glyph
    /// shader's own checks.
    #[cfg(feature = "testing")]
    pub fn forge_slot_entry(&mut self, index: u32, entry: kui_records::SlotEntry) {
        self.slots.forge(index as usize, entry);
    }

    /// The series range points slab, once a range was written: for tests
    /// that copy it out inside a frame ([`Self::render_full_after`]).
    #[cfg(feature = "testing")]
    pub fn range_points_buffer(&self) -> Option<wgpu::Buffer> {
        self.uploader
            .has_slab(SlabId::Points)
            .then(|| self.uploader.buffer(SlabId::Points).clone())
    }

    /// The series range headers slab, once a range was written.
    #[cfg(feature = "testing")]
    pub fn range_headers_buffer(&self) -> Option<wgpu::Buffer> {
        self.uploader
            .has_slab(SlabId::RangeHeaders)
            .then(|| self.uploader.buffer(SlabId::RangeHeaders).clone())
    }

    /// The series-draw slab, once a series record was placed: a window
    /// with no chart has none.
    #[cfg(feature = "testing")]
    pub fn series_draws_buffer(&self) -> Option<wgpu::Buffer> {
        self.uploader
            .has_slab(SlabId::SeriesDraws)
            .then(|| self.uploader.buffer(SlabId::SeriesDraws).clone())
    }

    /// The device's zeroed buffer the series bind group binds, once the
    /// window draws series, for a range slab it has not made yet: `None`
    /// until the device's first window that draws series makes it.
    #[cfg(feature = "testing")]
    pub fn series_stand_in(&self) -> Option<wgpu::Buffer> {
        self.shared
            .kinds
            .stand_in_made()
            .then(|| self.shared.kinds.stand_in(self.shared.device()).clone())
    }

    /// The slot table's buffer, distinct from the series stand-in.
    #[cfg(feature = "testing")]
    pub fn slot_table_buffer(&self) -> wgpu::Buffer {
        self.uploader.buffer(SlabId::Slots).clone()
    }

    /// The buffers the series bind group, as the window holds it now,
    /// binds for series draws: their records, the ranges' points and the
    /// ranges' headers. `None` until the window makes its series-draw slab;
    /// then each range slab not made yet is the stand-in
    /// ([`Self::series_stand_in`]).
    #[cfg(feature = "testing")]
    pub fn slotted_series_buffers(&self) -> Option<[wgpu::Buffer; 3]> {
        self.groups.series_bound.clone()
    }

    /// Overwrite every slab with garbage and forget it was ever written, as
    /// a loss of the slabs' contents would: the window requests a resync
    /// and draws nothing until a FULL delta rebuilds it. Waits for the GPU.
    #[cfg(feature = "testing")]
    pub fn simulate_content_loss(&mut self) {
        let _own = AllocRegion::Own.enter();
        self.begin();
        self.uploader.wait_idle(&self.shared);
        let garbage = [0xA5u8; 4096];
        for slab in SlabId::ALL {
            if !self.uploader.has_slab(slab) {
                continue;
            }
            let len = self.uploader.buffer(slab).size();
            self.uploader.batch(&self.shared, slab, |sink| {
                let mut at = 0;
                while at < len {
                    let chunk = (len - at).min(garbage.len() as u64);
                    sink.write(at, &garbage[..chunk as usize]);
                    at += chunk;
                }
            });
        }
        self.store.resync.lose();
        self.whole_next = true;
    }

    /// Encode with the layered order lists (the product) or one direct
    /// draw per run in painter's order (the reference renderer). The next
    /// frame builds its lists again; switching back to the layered lists
    /// layers everything again. For tests (`testing`) and the bench's
    /// measured reference (`metrics`); never a product path.
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub fn set_encode_mode(&mut self, mode: crate::encode::EncodeMode) {
        let _own = AllocRegion::Own.enter();
        if self.encoder.set_mode(mode) {
            self.store.restale();
            self.whole_next = true;
        }
    }

    /// The most rects a frame's damage keeps (16 by default, at most 64):
    /// past them boxes join the rect they add least area to. For tests and
    /// the bench's measurement of the cap.
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub fn set_damage_rects(&mut self, cap: usize) {
        self.encoder.set_damage_rects(cap);
    }

    /// Let a frame's damage lists take at most `slots` order slots (64 Ki at
    /// most and by default): past them the frame is full damage. For tests.
    #[cfg(feature = "testing")]
    pub fn set_damage_room(&mut self, slots: u32) {
        self.encoder.set_damage_room(slots);
    }

    /// The damaged rects the last [`Self::render`] gathered, each
    /// `x0, y0, x1, y1` in device pixels (half open): the rects it drew, or,
    /// for a frame it then redrew whole (too large, a list past its
    /// reservation), those it had gathered when it gave up.
    pub fn damage_rects(&self) -> &[[u32; 4]] {
        self.encoder.damage_rects()
    }

    /// The fewest records a direct unit holds ([`crate::DIRECT_MIN`] by
    /// default): a segment's run of one kind and layer at least this long
    /// draws directly at its block, with no order entries. The next frame
    /// drawn whole builds its lists again. For tests.
    #[cfg(feature = "testing")]
    pub fn set_direct_min(&mut self, direct_min: u32) {
        self.encoder.set_direct_min(direct_min);
    }

    /// How the lists split quads and glyphs between the slim and the full
    /// pipeline (for glyphs, the plain and the colour one): a block of
    /// consecutive slim runs between full runs of one list draws slim when
    /// it holds `slim_min` records or more ([`crate::SLIM_MIN`] by
    /// default); `slim` off draws every quad and glyph with the full
    /// pipeline. The next frame drawn whole builds its lists again. For
    /// tests and benches: a record gives the same pixels either way.
    #[cfg(feature = "testing")]
    pub fn set_quad_split(&mut self, slim_min: u32, slim: bool) {
        let hollow = self.encoder.split().hollow;
        self.encoder.set_split(crate::encode::Split {
            slim_min,
            slim,
            hollow,
        });
    }

    /// Whether a full quad draw that holds an inset shadow takes the inset
    /// strip (on by default): ten vertices a record, which leave each
    /// inset's untouched interior with no fragments. Off, every quad draws
    /// its 4-vertex strip. The next frame drawn whole builds its lists
    /// again, and the overlay band's next build takes it. For tests and
    /// benches: a record gives the same pixels either way.
    #[cfg(feature = "testing")]
    pub fn set_quad_hollow(&mut self, hollow: bool) {
        let split = self.encoder.split();
        self.encoder
            .set_split(crate::encode::Split { hollow, ..split });
    }

    /// Every structural frame cuts the painter list again, none patches
    /// the last cut in the store's windows (F-771 step 4a). For tests: a
    /// patching window must keep what a window that only cuts keeps.
    #[cfg(feature = "testing")]
    pub fn set_cuts_only(&mut self, on: bool) {
        self.encoder.set_cuts_only(on);
    }

    /// Each painter entry's absolute layer, as the last frame left them
    /// (barriers 0). For tests: an incremental update must leave what a
    /// window layering from scratch computes.
    #[cfg(feature = "testing")]
    pub fn layers(&self) -> Vec<u32> {
        self.encoder.layers().to_vec()
    }

    /// Each painter entry's epoch, as the last frame left them (its
    /// group's; barriers 0), which a frame drawn in damaged rects reads.
    /// For tests: a patched cut must open its groups in a fresh window's
    /// epochs (F-771 step 4a).
    #[cfg(feature = "testing")]
    pub fn epochs(&self) -> Vec<u32> {
        self.encoder.epochs()
    }

    /// Of the last frame's [`FrameReport::groups_visited`], the visits for
    /// the bases and absolute layers: every group on a frame that computed
    /// them whole, else the groups whose base may have moved (F-771 step
    /// 3). For tests: a cut's visits for the layers, with its kept groups,
    /// are a fresh build's.
    #[cfg(feature = "testing")]
    pub fn groups_rebased(&self) -> u32 {
        self.encoder.groups_rebased()
    }

    /// Container groups the last structural frame kept whole, not rebased
    /// by it or by a frame since, whose base is not 0: such a group keeps
    /// its base from the cut before (F-771 step 3), and tests check they
    /// meet one. For tests.
    #[cfg(feature = "testing")]
    pub fn kept_groups_based(&self) -> u32 {
        self.encoder.kept_based()
    }

    /// The groups a patched cut's windows opened that it kept whole, as a
    /// cut keeps a group whose runs and children are unchanged (F-771
    /// step 4a). For tests: a positive control of that path.
    #[cfg(feature = "testing")]
    pub fn window_groups_kept(&self) -> u32 {
        self.encoder.window_kept()
    }

    /// Of [`Self::window_groups_kept`], the top groups (their parent
    /// outside the windows) whose carried base is not 0 and that hold a
    /// child group: nothing rebases such a group, so it keeps its base only
    /// by the carry (F-771 step 4a, council round 2). For tests: a positive
    /// control of that case.
    #[cfg(feature = "testing")]
    pub fn window_tops_kept_based(&self) -> u32 {
        self.encoder.window_tops_based()
    }

    /// The old child groups the last patched cut carried nowhere, whose
    /// entry footprints it vacated in their old parents' containers (F-771
    /// step 4a). For tests: a positive control of that path.
    #[cfg(feature = "testing")]
    pub fn window_groups_departed(&self) -> u32 {
        self.encoder.window_departed()
    }

    /// The draw buckets the last list build sized, per epoch its highest
    /// layer's worth. For tests: a frame that lowers the top layer sizes
    /// them as a fresh build does (F-771 step 3).
    #[cfg(feature = "testing")]
    pub fn buckets_built(&self) -> usize {
        self.encoder.buckets_built()
    }

    /// The drawn kinds the window walks: the store's last placement of a
    /// delta's segment writes, and the main draw lists' last build. Each is
    /// every kind (4) while the window holds a series draw, and the three
    /// before series draws in a window with no chart; the lists drop back
    /// at their first build after the last series draw goes. The first
    /// reads the place pass only: an overlay segment that brings the first
    /// series run is placed over every kind while it reads 3, and the
    /// refresh and the removals read the store's series state themselves.
    /// For tests.
    #[cfg(feature = "testing")]
    pub fn kinds_walked(&self) -> (u8, u32) {
        (self.store.kinds_placed(), self.encoder.kinds_built())
    }

    /// Whether the main draw lists wait for a build: a frame drawn in
    /// damaged rects or not drawn leaves them waiting after a structural,
    /// layer or unpatched address change, and the next frame drawn whole
    /// builds them (F-771). For tests.
    #[cfg(feature = "testing")]
    pub fn lists_waiting(&self) -> bool {
        self.encoder.lists_waiting()
    }

    /// The next frame drawn whole builds the main draw lists again, as the
    /// last build did (with slack, or exact), from the same painter list
    /// and layers. For tests: the lists a frame built after frames drawn
    /// in rects must equal those.
    #[cfg(feature = "testing")]
    pub fn build_lists_again(&mut self) {
        self.encoder.build_again();
    }

    /// The main draw lists: the order list, and each item as (slot,
    /// ordered, full, first, count). For tests.
    #[cfg(feature = "testing")]
    pub fn draw_lists(&self) -> (Vec<u32>, Vec<crate::encode::DrawListItem>) {
        self.encoder.draw_lists()
    }

    /// The bytes the main draw lists' scratch holds room for: it grows only
    /// with a build after a structural change (on the next frame drawn
    /// whole), never for a change of addresses or classes alone. For tests.
    #[cfg(feature = "testing")]
    pub fn lists_capacity(&self) -> usize {
        self.encoder.lists_capacity()
    }

    /// The bytes the damage scratch (the store's notes, the boxes, the
    /// hits, the damage lists) holds room for: reserved at window creation,
    /// so it stays the same whatever a frame damages. For tests.
    #[cfg(feature = "testing")]
    pub fn damage_capacity(&self) -> usize {
        self.store.notes_capacity() + self.encoder.damage_capacity()
    }

    /// An upload wait times out now, as one past its bound inside the next
    /// frame would: the window asks for a resync at its next apply. For
    /// tests.
    #[cfg(feature = "testing")]
    pub fn time_out_an_upload_wait(&mut self) {
        self.uploader.time_out();
    }

    /// Total `Containers::update` `geom()` evaluations performed so far. For
    /// tests verifying `O(|dirty subtree|)` updates and zero calls on
    /// unchanged sub-pixel scrolls.
    #[cfg(feature = "testing")]
    pub fn row_geom_calls(&self) -> u64 {
        self.encoder.geom_calls()
    }

    /// The submission the order ring's current region is tagged with (no
    /// later write may go into it in place before that one is done), and
    /// the window's last submission. For tests.
    #[cfg(feature = "testing")]
    pub fn order_region_tag(&self) -> (u64, u64) {
        (self.encoder.ring_current_tag(), self.uploader.fence().last)
    }

    /// The most instances a region of the order ring may grow to, in place
    /// of the device's binding limit (never below the region's size now):
    /// lists past it draw run by run. The next frame drawn whole builds its
    /// lists again. For tests.
    #[cfg(feature = "testing")]
    pub fn set_order_ring_most(&mut self, most: u32) {
        self.encoder.set_ring_most(most);
    }

    /// Draw into `target` what changed since the picture the last frame
    /// left there, and submit: the product's entry. When nothing changed,
    /// nothing is drawn or submitted ([`Outcome::IdenticalComposite`]); when
    /// the changes damage at most a few rects, only those are filled with
    /// the clear colour and drawn again ([`Outcome::Damaged`]); else
    /// everything is ([`Outcome::Full`]). The picture is the same as
    /// [`Self::render_full`]'s, pixel for pixel.
    ///
    /// The picture is this window's last frame into `target` at its size:
    /// nothing else may draw into `target` between two calls, or the next
    /// frame draws only what this window changed over what the other
    /// drew. A frame that draws nothing because the device is lost or a
    /// resync is awaited says so in [`FrameReport::device_lost`] and
    /// [`FrameReport::awaiting_resync`], which come before its `outcome`
    /// (left [`Outcome::Full`]).
    pub fn render(&mut self, target: &RetainedTarget) -> FrameReport {
        self.draw(target, |_| {}, PassTiming::Own, || {}, Draw::Damaged)
            .0
    }

    /// Redraw everything into `target` and submit: the reference. A
    /// [`Self::render`] after it redraws everything too.
    pub fn render_full(&mut self, target: &RetainedTarget) -> FrameReport {
        self.render_full_after(target, |_| {})
    }

    /// As [`Self::render_full`], with `before` encoded ahead of the frame's
    /// draws in the same command buffer (after its staged copies). For
    /// measurement and tests, such as a pass that keeps the GPU busy.
    pub fn render_full_after(
        &mut self,
        target: &RetainedTarget,
        before: impl FnOnce(&mut wgpu::CommandEncoder),
    ) -> FrameReport {
        self.draw(target, before, PassTiming::Own, || {}, Draw::Full)
            .0
    }

    /// As [`Self::render_full`], timed by the caller: the frame's pass
    /// writes `timestamps` (the caller's query set), `before_submit` runs
    /// right before the frame's command buffer is finished and submitted
    /// (where the caller's whole-submit bracket starts), and the frame's
    /// submission index comes back with its report (`None` when nothing
    /// was submitted). For an external timer: the bench's harness, which
    /// resolves the timestamps once that submission is complete.
    ///
    /// Use it on a window made with `gpu_timing_frames: 0`. The window's
    /// own timer writes nothing for such a frame, so its
    /// [`Self::read_gpu_times`] would return a stale value for it (a debug
    /// build asserts).
    pub fn render_full_timed(
        &mut self,
        target: &RetainedTarget,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        before_submit: impl FnOnce(),
    ) -> (FrameReport, Option<wgpu::SubmissionIndex>) {
        debug_assert!(
            self.timer.is_none(),
            "render_full_timed on a window with its own timer"
        );
        self.draw(
            target,
            |_| {},
            PassTiming::External(timestamps),
            before_submit,
            Draw::Full,
        )
    }

    fn draw(
        &mut self,
        target: &RetainedTarget,
        before: impl FnOnce(&mut wgpu::CommandEncoder),
        timing: PassTiming<'_>,
        before_submit: impl FnOnce(),
        how: Draw,
    ) -> (FrameReport, Option<wgpu::SubmissionIndex>) {
        let _own = AllocRegion::Own.enter();
        self.begin();
        let frame = self.frame;
        let mut report = FrameReport {
            frame,
            ..FrameReport::default()
        };
        if self.lost || self.store.resync.is_lost() {
            // Staged copies (texture writes) go out now rather than wait, and
            // the frame ends: the next runs its own completion check.
            if !self.uploader.end_unsubmitted(&self.shared) {
                self.store.unsubmitted(self.uploader.fence().last);
            }
            report.device_lost = self.lost;
            report.awaiting_resync = !self.lost;
            self.picture = None;
            self.store.set_noting(false);
            self.rows.set_noting(false);
            self.frame_begun = false;
            return (report, None);
        }
        let picture = (target.id, target.size());
        self.prepare_frame(picture, how, &mut report);
        let Self {
            shared,
            config,
            uploader,
            store,
            rows,
            encoder: lists,
            groups,
            timer,
            ..
        } = self;
        if report.outcome == Outcome::IdenticalComposite {
            // Nothing to draw into the retained target: the writes stay
            // where they went (the next frame's lists or the overlay band
            // read them), and staged copies go out alone.
            let alone = uploader.end_unsubmitted(shared);
            // A staged write of the full lists went out with the copies.
            lists.ring_carried(uploader.fence().last);
            if !alone {
                // No submission carries what this frame freed.
                store.unsubmitted(uploader.fence().last);
            }
            lists.count_identical(alone);
            store.drawn();
            rows.drawn();
            if uploader.resync_pending() {
                // A wait timed out: the picture may hold what the GPU read
                // from a reused buffer.
                self.picture = None;
                store.set_noting(false);
                rows.set_noting(false);
            }
            report.frame = 0;
            self.frame_begun = false;
            return (report, None);
        }
        let mut encoder = gpu::encoder(shared.device());
        uploader.encode_copies(&mut encoder);
        {
            let _measure = AllocRegion::Measure.enter();
            before(&mut encoder);
        }
        #[cfg(feature = "metrics")]
        let start = std::time::Instant::now();
        let writes = match timing {
            PassTiming::Own => timer.as_ref().map(|timer| timer.writes(frame)),
            PassTiming::External(writes) => writes,
        };
        let recorded = if let Outcome::Damaged(_) = report.outcome {
            lists.record_damage(
                &mut encoder,
                &target.view,
                target.extent(),
                target.texture_size(),
                &shared.kinds,
                groups,
                writes,
                uploader.fence().open(),
            )
        } else {
            lists.record(
                &mut encoder,
                &target.view,
                target.extent(),
                target.texture_size(),
                config.clear,
                &shared.kinds,
                groups,
                writes,
                uploader.fence().open(),
            )
        };
        #[cfg(feature = "metrics")]
        {
            report.encode_ns += start.elapsed().as_nanos() as u64;
        }
        report.draws = recorded.draws;
        report.full_draws = recorded.full_draws;
        report.color_draws = recorded.color_draws;
        report.instances = recorded.instances;
        report.effect_barriers = recorded.barriers;
        before_submit();
        #[cfg(feature = "metrics")]
        let start = std::time::Instant::now();
        let index = uploader.submit_frame(shared, encoder);
        #[cfg(feature = "metrics")]
        {
            report.submit_ns = start.elapsed().as_nanos() as u64;
        }
        if index.is_none() {
            // Nothing was submitted (wgpu 31's `None`), which KUI sees only
            // on a lost or destroyed device (`DeviceShared::submit`, which
            // set the lost flag): the frame drew nothing, and the uploader
            // asked for a resync, so no picture is kept below.
            report.device_lost = true;
        }
        if let Outcome::Damaged(_) = report.outcome {
            lists.count_partial();
        }
        store.drawn();
        rows.drawn();
        // Damage notes are taken while there is a picture to damage. A wait
        // that timed out (a buffer or region reused while the GPU may read
        // it) leaves no picture to trust: the next frame is drawn whole.
        let kept = how == Draw::Damaged && !uploader.resync_pending();
        store.set_noting(kept);
        rows.set_noting(kept);
        self.picture = kept.then_some(picture);
        self.whole_next = false;
        self.frame += 1;
        self.frame_begun = false;
        (report, index)
    }

    /// Keep a delta's modal dim: the composite draws it from the next
    /// frame, and a new modal regroups the band's items at its start. The
    /// amount is cleaned as [`FrameDelta::set_base_dim`] cleans it, since
    /// a writer may fill [`kui_records::Riders::base_dim`] by hand (a NaN
    /// would otherwise owe a composite every frame), and a zero amount
    /// drops its modal (no dim draws the same picture whichever it names).
    #[cold]
    #[inline(never)]
    fn take_dim(&mut self, dim: BaseDim) {
        let dim = if dim.amount > 0.0 {
            BaseDim {
                amount: dim.amount.min(1.0),
                ..dim
            }
        } else {
            BaseDim::default()
        };
        if self.band.is_none() && dim.amount == 0.0 {
            // No dim, and none was ever drawn: a window without a band keeps
            // its zero band cost when a core sends the rider every frame.
            return;
        }
        let max_runs = self.config.max_runs;
        let band = self
            .band
            .get_or_insert_with(|| Box::new(BandState::new(max_runs)));
        if band.dim == dim {
            return;
        }
        let modal = band.modal();
        band.dim = dim;
        band.dim_owed.set(true);
        if band.modal() != modal {
            self.store.mark_band_list_dirty();
        }
    }

    /// Refresh overlay-band draw items and track whether the band owes a
    /// composite present (active band changed, or emptied after being drawn,
    /// or its dim changed and no composite drew it yet).
    #[cold]
    #[inline(never)]
    fn update_band(&mut self, wanted: FrameGlobals) -> EmitterTick {
        let max_runs = self.config.max_runs;
        let planned_ns = self.planned_time_ns;
        let tick = self
            .store
            .sync_emitter_schedule(planned_ns, self.config.scale);
        let band = self
            .band
            .get_or_insert_with(|| Box::new(BandState::new(max_runs)));
        let time_changed = band.last_planned_ns != Some(planned_ns);
        let prev_had_emitters = band.has_emitter_items;
        if self.store.take_band_list_dirty() || tick.items_changed {
            let cap_before = band.items.capacity();
            let modal = band.modal().and_then(|id| self.store.band_entry_of(id));
            let built = crate::encode::build_band_items(
                self.store.band_painter(),
                self.store.emitter_records(),
                planned_ns,
                self.config.scale,
                modal,
                &mut band.items,
            );
            #[cfg(feature = "testing")]
            self.encoder.hollow_band(&mut band.items);
            band.has_emitter_items = built.has_emitters;
            if built.dimmed != band.dimmed {
                // A new split owes a composite even when a present
                // composite between the apply and this render already paid
                // the dim (with the old split).
                *band.dirty.get_mut() = true;
                band.dimmed = built.dimmed;
            }
            if band.items.capacity() > cap_before {
                self.store.count_table_grow();
            }
        }
        band.last_planned_ns = Some(planned_ns);
        let now_has_emitters = band.has_emitter_items;
        let emitter_changed =
            (now_has_emitters && time_changed) || (prev_had_emitters && !now_has_emitters);
        let band_changed = self.store.band_changed();
        let band_row_moved = !band.items.is_empty()
            && !self.rows.moved().is_empty()
            && self.store.band_painter().iter().any(|entry| {
                entry.slot != crate::store::BARRIER
                    && self
                        .rows
                        .was_moved(self.store.runs()[entry.run as usize].row)
            });
        let band_env_changed = self.whole_next
            || self.rows.whole_since()
            || !self.dashes_written
            || self.globals != Some(wanted);
        if !band.items.is_empty() {
            if band_changed || band_row_moved || band_env_changed || emitter_changed {
                *band.dirty.get_mut() = true;
            }
        } else {
            *band.dirty.get_mut() = *band.drawn_last.get_mut();
        }
        if *band.dim_owed.get_mut() {
            // The composite draws the new dim even when nothing else moved;
            // owed until one does (`encode_composite`), so a second render
            // before it cannot drop it.
            *band.dirty.get_mut() = true;
        }
        tick
    }

    /// Decide whether a frame can draw incrementally from the last `picture`
    /// or must redraw whole, recording `report.outcome` and `report.full_reason`.
    fn choose_outcome(
        &mut self,
        picture: (u64, (u32, u32)),
        how: Draw,
        wanted: FrameGlobals,
        report: &mut FrameReport,
    ) {
        if how != Draw::Damaged {
            report.full_reason = Some(FullReason::Forced);
            return;
        }
        // Damage is drawn over the last picture only while all that
        // picture was drawn from is still current.
        if !self.whole_next
            && self.picture == Some(picture)
            && !self.rows.whole_since()
            && self.encoder.layered()
            && self.dashes_written
            && self.globals == Some(wanted)
        {
            damage_outcome(
                &mut self.encoder,
                &self.store,
                &self.rows,
                picture.1,
                report,
            );
            return;
        }
        report.full_reason = Some(if self.picture.is_some() && self.picture != Some(picture) {
            FullReason::TargetChanged
        } else if self.whole_next {
            FullReason::FullDelta
        } else if self.picture != Some(picture)
            || !self.dashes_written
            || self.globals != Some(wanted)
        {
            FullReason::TargetChanged
        } else if self.rows.whole_since() {
            FullReason::RowsWhole
        } else {
            FullReason::Forced
        });
        self.encoder.count_full(None);
    }

    /// A frame's lists, what it draws over `picture` (`how`: everything,
    /// or for [`Draw::Damaged`] the damaged rects, or nothing when nothing
    /// changed), and the writes those take, into the upload ring. Fills
    /// the report's list, outcome and upload fields and, with `metrics`,
    /// its encode time so far.
    fn prepare_frame(&mut self, picture: (u64, (u32, u32)), how: Draw, report: &mut FrameReport) {
        let (width, height) = picture.1;
        let clear = self.config.clear;
        let wanted = FrameGlobals::for_target(width, height)
            .with_scale(self.config.scale)
            .with_clear([clear.r, clear.g, clear.b, clear.a].map(|c| c as f32));
        // A window drawn before any apply still needs its identity rows;
        // resolved first, as the layering reads them.
        let row_bytes = if self.rows.is_pending() {
            self.rows.resolve()
        } else {
            0
        };
        #[cfg(feature = "metrics")]
        let start = std::time::Instant::now();
        let mut prepared = self.encoder.prepare(&mut self.store, &self.rows);
        if self.encoder.layered() {
            self.rows.clear_geom_touched();
        }
        let emitter_tick = if self.band.is_some() || self.store.has_band_state() {
            self.update_band(wanted)
        } else {
            EmitterTick::NONE
        };
        self.choose_outcome(picture, how, wanted, report);
        // The lists are built after the outcome, and only for a frame drawn
        // whole (F-771); the report reads them once built.
        let ring = finish_lists(
            &self.shared,
            &mut self.uploader,
            &mut self.groups,
            &mut self.encoder,
            &self.store,
            &mut prepared,
            report.outcome == Outcome::Full,
        );
        prepared.report(report);
        report.ordered_instances = self.encoder.ordered_instances();
        report.spare_slots = self.encoder.spare_slots();
        #[cfg(feature = "metrics")]
        {
            report.draw_list_ns = start.elapsed().as_nanos() as u64;
        }
        let Self {
            shared,
            uploader,
            store,
            rows,
            encoder: lists,
            globals,
            dashes_written,
            band,
            planned_time_ns,
            ..
        } = self;
        let damage_write = match report.outcome {
            Outcome::Damaged(_) => lists.damage_write(uploader.fence()),
            _ => None,
        };
        let order_bound = ring.map_or(0, |write| lists.order_bound(write))
            + damage_write.map_or(0, |_| lists.damage_bound());
        let globals_bytes = if *globals == Some(wanted) {
            0
        } else {
            size_of::<FrameGlobals>() as u64
        };
        let dash_bytes = if *dashes_written { 0 } else { DASH_TABLE_BYTES };
        let emitter_plan = if emitter_tick.any_drawing || emitter_tick.needs_rebase {
            emitter_frame_plan(store, band.as_deref(), *planned_time_ns, emitter_tick)
        } else {
            EmitterFramePlan::EMPTY
        };
        let bound = globals_bytes + row_bytes + dash_bytes + order_bound + emitter_plan.bound();
        if bound > 0 {
            uploader.reserve(bound);
        }
        if !*dashes_written {
            // The built-in patterns: the delta carries no dash writes yet.
            let table = DashEntry::default_table();
            uploader.batch(shared, SlabId::Dashes, |sink| {
                sink.write(0, bytemuck::cast_slice(&table));
            });
            *dashes_written = true;
            report.dash_bytes = DASH_TABLE_BYTES;
        }
        if row_bytes > 0 {
            uploader.batch(shared, SlabId::Rows, |sink| rows.write(sink));
        }
        if *globals != Some(wanted) {
            uploader.batch(shared, SlabId::Globals, |sink| {
                sink.write(0, bytemuck::bytes_of(&wanted))
            });
            *globals = Some(wanted);
            report.globals_bytes = size_of::<FrameGlobals>() as u64;
        }
        if emitter_plan.has_work() {
            emitter_plan.apply(shared, uploader, store, band.as_deref_mut());
        }
        #[cfg(feature = "metrics")]
        let start = std::time::Instant::now();
        if let Some(write) = ring {
            let pass = |sink: &mut dyn crate::upload::Sink| lists.write_order(write, sink);
            report.order_bytes = if write.fresh {
                uploader.batch_fresh(shared, SlabId::Order, pass)
            } else {
                uploader.batch(shared, SlabId::Order, pass)
            };
        }
        if let Some(write) = damage_write {
            let pass = |sink: &mut dyn crate::upload::Sink| lists.write_damage(write, sink);
            report.damage_bytes = if write.fresh {
                uploader.batch_fresh(shared, SlabId::Order, pass)
            } else {
                uploader.batch(shared, SlabId::Order, pass)
            };
        }
        #[cfg(feature = "metrics")]
        {
            report.encode_ns = report.draw_list_ns + start.elapsed().as_nanos() as u64;
        }
    }

    /// Update the planned presentation time when the compositor replans a
    /// frame's target present timestamp without a new [`FrameDelta`].
    ///
    /// When live overlay-band emitters exist, immediately updates the emitter
    /// schedule, refreshes band draw items if an emitter started or expired
    /// across the replan, and writes the 16-byte [`EmitterGlobals`] uniform
    /// so a subsequent [`Self::composite`] evaluates at `target`.
    ///
    /// Call it between [`Self::render`] and [`Self::composite`], or between
    /// frames once the last composite is noted
    /// ([`Self::note_band_submission`]). A replan after a composite whose
    /// submission is not yet noted trips a `debug_assert!` (a release build
    /// waits for every submission so far before it writes the uniform, as
    /// [`Self::note_band_submission`] says).
    ///
    /// Cost: on a staged frame the uniform write goes out as a queue
    /// submission of its own. The supported order (render, replan,
    /// composite) is almost always staged, because the retained pass was
    /// just submitted, so a host that replans every frame pays two
    /// submissions a frame. If that shows in a measurement, the write can
    /// ride the composite's encoder instead.
    pub fn note_replanned_target(&mut self, target: PresentTime) {
        let _own = AllocRegion::Own.enter();
        if target.host_ns == 0 || target.host_ns == self.planned_time_ns {
            return;
        }
        self.planned_time_ns = target.host_ns;
        if self.lost || self.store.resync.is_lost() || !self.store.has_emitters() {
            return;
        }
        self.replan_band_emitters(target.host_ns);
    }

    #[cold]
    #[inline(never)]
    fn replan_band_emitters(&mut self, planned_ns: u64) {
        debug_assert!(
            self.band
                .as_deref_mut()
                .is_none_or(|b| !*b.encoded.get_mut()),
            "WindowRenderer::note_replanned_target after a composite whose submission was \
             not noted: call it between render and composite, or note the composite first"
        );
        let scale = self.config.scale;
        if self.frame_begun {
            let tick = self.store.sync_emitter_schedule(planned_ns, scale);
            if tick.items_changed {
                self.store.mark_band_list_dirty();
            }
            return;
        }
        let max_runs = self.config.max_runs;
        let tick = self.store.sync_emitter_schedule(planned_ns, scale);
        let band = self
            .band
            .get_or_insert_with(|| Box::new(BandState::new(max_runs)));
        let prev_had_emitters = band.has_emitter_items;
        if self.store.take_band_list_dirty() || tick.items_changed {
            let cap_before = band.items.capacity();
            let modal = band.modal().and_then(|id| self.store.band_entry_of(id));
            let built = crate::encode::build_band_items(
                self.store.band_painter(),
                self.store.emitter_records(),
                planned_ns,
                scale,
                modal,
                &mut band.items,
            );
            #[cfg(feature = "testing")]
            self.encoder.hollow_band(&mut band.items);
            band.has_emitter_items = built.has_emitters;
            if built.dimmed != band.dimmed {
                // As in `update_band`: a new split owes a composite.
                *band.dirty.get_mut() = true;
                band.dimmed = built.dimmed;
            }
            if band.items.capacity() > cap_before {
                self.store.count_table_grow();
            }
        }
        band.last_planned_ns = Some(planned_ns);
        if band.has_emitter_items || prev_had_emitters {
            *band.dirty.get_mut() = true;
        }
        let emitter_plan = emitter_frame_plan(&self.store, Some(band), planned_ns, tick);
        if emitter_plan.has_work() {
            self.begin();
            self.uploader.reserve(emitter_plan.bound());
            emitter_plan.apply(
                &self.shared,
                &mut self.uploader,
                &mut self.store,
                self.band.as_deref_mut(),
            );
            self.uploader.end_unsubmitted(&self.shared);
            self.frame_begun = false;
        }
    }

    /// Next host timestamp (nanoseconds) when overlay-band emitters need a
    /// frame, or `None` when idle. `Some(0)` means every refresh: a frame at
    /// each of the display's presents, not a deadline in the past.
    ///
    /// - `visible == false` (the window is occluded, minimized or hidden):
    ///   `None` for every emitter, one-shots included. A hidden window does
    ///   no emitter work; the first frame after it is shown again evaluates
    ///   at its own planned time, so a one-shot that ended meanwhile is
    ///   erased there and one still running carries on.
    /// - One-shot emitters: `Some(0)` while drawing (including across expiry
    ///   until the post-expiry erase frame has rendered), `Some(start_ns)`
    ///   when only delayed one-shots exist, and `None` once expired and
    ///   erased. A zero life without [`EmitterRec::looping`] has expired.
    /// - Ambient loops ([`EmitterRec::looping`]): `Some(last_planned_ns +
    ///   min_step_ns)` using each loop's perceptual-step interval
    ///   ([`EmitterRec::loop_step_ns`]), or `Some(start_ns)` when delayed.
    /// - Non-band windows return `None` in a single pointer check.
    ///
    /// The schedule reads the planned time each [`FrameDelta`] carries
    /// (`delta.target.host_ns`): a host that leaves it 0 never advances
    /// it, and a debug build asserts on such a delta while emitters live.
    pub fn emitter_wake_ns(&self, visible: bool) -> Option<u64> {
        self.store.emitter_wake_ns(visible)
    }

    /// Whether the window currently has active overlay-band (`Layer::Overlay`)
    /// draws that [`Self::composite`] will encode over the retained target.
    pub fn has_band(&self) -> bool {
        !self.lost
            && !self.store.resync.is_lost()
            && self.band.as_deref().is_some_and(|b| !b.items.is_empty())
    }

    /// Whether the overlay band draws an emitter ([`EmitterRec`]) or holds
    /// one that starts later ([`Self::emitter_wake_ns`]): emitters move with
    /// no delta, so a host applies an empty one at a frame whose time an
    /// emitter is due at, and the band draws there alone. Static overlay
    /// runs change only through deltas.
    ///
    /// [`EmitterRec`]: kui_records::EmitterRec
    pub fn has_band_emitters(&self) -> bool {
        !self.lost
            && !self.store.resync.is_lost()
            && (self.band.as_deref().is_some_and(|b| b.has_emitter_items)
                || self.store.emitter_wake_ns(true).is_some())
    }

    /// Whether the overlay band requires a composite present even when
    /// [`Self::render`] returned [`Outcome::IdenticalComposite`]: `true` when
    /// active band draws changed since the last [`Self::composite`], or when
    /// the band became empty after a previous composite drew band pixels (one
    /// clean composite-only present clears the drawable, then idle draws 0
    /// frames), or when a delta changed the modal dim
    /// ([`FrameDelta::set_base_dim`]) and no composite has drawn it yet.
    ///
    /// Always returns `false` when the device is lost (preventing wake loops).
    /// During an awaited resync it may remain `true` for one composite pass,
    /// which encodes no band draws and clears the flag.
    pub fn has_band_work(&self) -> bool {
        !self.lost && self.band.as_deref().is_some_and(|b| b.dirty.get())
    }

    /// Fence subsequent in-place slab writes and block retirements against
    /// `index`, the submission carrying a [`Self::composite`] pass.
    ///
    /// Returns `true` when the preceding [`Self::composite`] encoded
    /// overlay-band draws from this window's slabs (and `index` was therefore
    /// registered with the uploader's fence), or `false` when no band draw was
    /// encoded (a no-op with zero uploader work). Callers may call this
    /// unconditionally after every composite submission without keeping a
    /// separate mirror of [`Self::has_band`].
    ///
    /// Must be called after the frame's [`Self::render`] and [`Self::composite`]
    /// have completed (never between [`Self::apply`] and [`Self::render`]), and
    /// before the next frame begins (`apply`, `render`, `write_texture`, or
    /// `begin_frame`): violating either trips a `debug_assert!`. A release
    /// build whose next frame begins with the note missing waits there for
    /// every submission so far instead, counted in
    /// [`UploadStats::unnoted_band_waits`]: safe, but a stall a frame, so a
    /// host must still note. If multiple composites are submitted before the
    /// next frame, note the index of the last submitted composite. Submit
    /// the composite's encoder before the next frame begins; one dropped
    /// unsubmitted after [`Self::composite`] still costs that wait.
    pub fn note_band_submission(&mut self, index: wgpu::SubmissionIndex) -> bool {
        let _own = AllocRegion::Own.enter();
        debug_assert!(
            !self.frame_begun,
            "WindowRenderer::note_band_submission must be called after render/composite, \
             not between apply and render"
        );
        let Some(band) = self.band.as_deref_mut() else {
            return false;
        };
        let encoded = band.encoded.get_mut();
        if !*encoded {
            return false;
        }
        *encoded = false;
        self.uploader.note_external_submission(index);
        true
    }

    /// Number of merged direct draws currently queued for the overlay band.
    /// For tests.
    #[cfg(feature = "testing")]
    pub fn band_draw_count(&self) -> u32 {
        self.band.as_deref().map_or(0, |b| b.items.len() as u32)
    }

    /// Record the window-present composite of `target`, as this window's frames
    /// left it, onto `drawable` (a window's drawable, in
    /// [`RetainedTarget::FORMAT`]) into `encoder`, which the caller submits.
    /// The drawable is cleared to the window's clear colour, takes the
    /// target's pixels where the target covers it from the top left, and then
    /// draws any active overlay-band (`Layer::Overlay`) records in the same
    /// render pass directly from this window's slabs. Under a modal dim
    /// ([`FrameDelta::set_base_dim`]) the clear colour, the target's pixels
    /// and the band records before the modal are drawn at `1 - dim` of
    /// their linear colour.
    ///
    /// This is the window present path: it clears [`Self::has_band_work`] and
    /// arms the submission fence. After submitting `encoder`, the caller must
    /// pass the submission's index to [`Self::note_band_submission`] before
    /// starting the next frame. For offscreen screenshots or readback without
    /// disturbing present state, use [`Self::composite_for_capture`]. On a lost
    /// device wgpu drops the calls without a panic (tested), so the caller
    /// need not check.
    ///
    /// # Panics
    ///
    /// When `drawable` is not in [`RetainedTarget::FORMAT`].
    pub fn composite(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &RetainedTarget,
        drawable: &wgpu::Texture,
    ) {
        self.composite_timed(encoder, target, drawable, None);
    }

    /// Record a capture/readback composite of `target` plus any active
    /// overlay-band draws onto an offscreen `drawable` without clearing
    /// [`Self::has_band_work`] or arming [`Self::note_band_submission`].
    ///
    /// Because capture reads this window's slabs without registering a fence
    /// entry, the caller must wait for the capture submission to complete
    /// before starting the next frame that writes slabs.
    ///
    /// # Panics
    ///
    /// When `drawable` is not in [`RetainedTarget::FORMAT`].
    pub fn composite_for_capture(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &RetainedTarget,
        drawable: &wgpu::Texture,
    ) {
        let _own = AllocRegion::Own.enter();
        self.encode_composite(encoder, target, drawable, None, false);
    }

    /// As [`Self::composite`], its pass writing `timestamps` (the caller's
    /// query set): for an external timer, the bench's harness.
    ///
    /// # Panics
    ///
    /// As [`Self::composite`].
    pub fn composite_timed(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &RetainedTarget,
        drawable: &wgpu::Texture,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        let _own = AllocRegion::Own.enter();
        self.encode_composite(encoder, target, drawable, timestamps, true);
    }

    fn encode_composite(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &RetainedTarget,
        drawable: &wgpu::Texture,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        track_present: bool,
    ) {
        let pipelines = &self.shared.composite;
        // The layers, bottom first: the retained target alone until the
        // float layer lands.
        let layers = [composite::Layer {
            group: &target.composite,
            size: target.size(),
        }];
        let band_state = self.band.as_deref();
        let has_band =
            band_state.is_some_and(|b| !self.store.resync.is_lost() && !b.items.is_empty());
        let band = has_band.then(|| {
            let b = band_state.expect("has_band requires BandState");
            composite::Band {
                items: &b.items,
                kinds: &self.shared.kinds,
                groups: &self.groups,
                globals_extent: self
                    .globals
                    .map(|g| (g.viewport[0] as u32, g.viewport[1] as u32)),
                dimmed: b.dimmed,
            }
        });
        let dim = band_state.map_or(0.0, |b| b.dim.amount);
        composite::encode(
            encoder,
            pipelines,
            &layers,
            drawable,
            self.config.clear,
            dim,
            timestamps,
            band,
        );
        if track_present && let Some(b) = band_state {
            b.drawn_last.set(has_band);
            b.dirty.set(false);
            b.dim_owed.set(false);
            if has_band {
                b.encoded.set(true);
            }
        }
    }

    /// The newest submission the window's fence has numbered (its own
    /// frames' and staged copies'): a test's check that a frame submitted
    /// nothing.
    #[cfg(feature = "testing")]
    pub fn last_submission(&self) -> u64 {
        self.uploader.fence().last
    }

    /// Every counter so far.
    pub fn counters(&self) -> Counters {
        Counters {
            route: Some(self.uploader.route()),
            frames: self.frame - 1,
            upload: self.uploader.stats(),
            store: self.store.stats(),
            encode: self.encoder.stats,
            damage: self.encoder.damage_stats(),
            resync_requests: self.store.resync.requests,
            row_errors: self.rows.out_of_range + self.rows.depth_exceeded,
            stale_row_writes: self.rows.stale_writes,
            invalid_gpu_times: self.timer.as_ref().map_or(0, GpuTimer::invalid),
            lock: self.uploader.lock_waits(),
            glyphs: self.slots.stats(),
        }
    }

    /// Append the pass time of each frame since the last call (at most the
    /// configured number) in milliseconds; nothing without timestamps. A
    /// frame whose timestamps give no reading appends nothing and counts in
    /// [`Counters::invalid_gpu_times`]. Waits for the GPU and allocates:
    /// measurement only.
    pub fn read_gpu_times(&mut self, out: &mut Vec<f64>) {
        if let Some(timer) = self.timer.as_mut() {
            // Metal resolves a frame's timestamps reliably only once that
            // frame is complete; a resolve right behind it can read the
            // end of its pass unwritten.
            let _measure = AllocRegion::Measure.enter();
            self.uploader.settle(&self.shared);
            timer.read(&self.shared, self.frame, out);
        }
    }
}

impl Drop for WindowRenderer {
    /// Give back the window's references into the device's glyph atlas.
    fn drop(&mut self) {
        let _own = AllocRegion::Own.enter();
        self.slots.release_all(self.shared.atlas.keys());
    }
}

/// `delta`'s palette writes into the palette slab through `sink`: the
/// bytes written.
fn write_palette(delta: &FrameDelta, sink: &mut dyn crate::upload::Sink) -> u64 {
    let mut bytes = 0;
    for write in delta.palette_writes() {
        let entries: &[u8] = bytemuck::cast_slice(delta.palette_entries(write));
        sink.write(u64::from(write.first) * 16, entries);
        bytes += entries.len() as u64;
    }
    bytes
}

/// Set `clear` to the last entry `delta` writes to palette slot `slot`,
/// and note a change in `event` (`F-350`). A translucent entry is a debug
/// assertion; a release build keeps `clear` and notes the entry. Cold:
/// only an apply with palette writes reaches it.
#[cold]
#[inline(never)]
fn follow_clear_slot(
    delta: &FrameDelta,
    slot: u16,
    clear: &mut wgpu::Color,
    event: &mut Option<ClearSlotEvent>,
) {
    let at = usize::from(slot);
    let mut found = None;
    for write in delta.palette_writes() {
        let entries = delta.palette_entries(write);
        let first = write.first as usize;
        if let Some(entry) = at.checked_sub(first).and_then(|i| entries.get(i)) {
            found = Some(*entry);
        }
    }
    let Some(entry) = found else {
        return;
    };
    let [r, g, b, alpha] = entry.rgba;
    let opaque = (alpha - 1.0).abs() <= 1e-4;
    debug_assert!(
        opaque,
        "clear slot {slot} needs an opaque palette entry, not alpha {alpha}"
    );
    if !opaque {
        *event = Some(ClearSlotEvent::NonOpaque { slot, alpha });
        return;
    }
    let next = wgpu::Color {
        r: f64::from(r),
        g: f64::from(g),
        b: f64::from(b),
        a: 1.0,
    };
    if *clear != next {
        *clear = next;
        *event = Some(ClearSlotEvent::Changed(kui_types::Color::rgb(
            kui_types::linear_to_srgb_u8(r),
            kui_types::linear_to_srgb_u8(g),
            kui_types::linear_to_srgb_u8(b),
        )));
    }
}

/// `scale` when it is finite and positive, else 1.
fn valid_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceOptions;

    #[test]
    fn rows_whole_sets_full_reason_rows_whole() {
        let shared =
            DeviceShared::new(&DeviceOptions::default()).expect("test requires a Metal adapter");
        let mut window = WindowRenderer::new(
            &shared,
            WindowConfig {
                max_quads: 64,
                max_lines: 64,
                max_rows: 16,
                max_segments: 16,
                staging_region_bytes: 64 << 10,
                ..WindowConfig::default()
            },
        );
        let target = RetainedTarget::new(&shared, 64, 64);
        let mut full = FrameDelta::new();
        full.flags.insert(DeltaFlags::FULL);
        window.apply(&full);
        let first = window.render(&target);
        assert_eq!(first.full_reason, Some(FullReason::FullDelta));

        // Simulate a whole-table row invalidation on a live picture without a
        // FULL delta or target change: `prepare_frame` must report RowsWhole.
        window.rows.lose();
        let next = window.render(&target);
        assert_eq!(next.outcome, Outcome::Full);
        assert_eq!(next.full_reason, Some(FullReason::RowsWhole));
    }

    /// A small window whose clear colour follows palette slot 1, from
    /// `clear`.
    fn clear_slot_window(shared: &Arc<DeviceShared>, clear: wgpu::Color) -> WindowRenderer {
        WindowRenderer::new(
            shared,
            WindowConfig {
                max_quads: 64,
                max_lines: 64,
                max_rows: 16,
                max_segments: 16,
                staging_region_bytes: 64 << 10,
                clear,
                clear_slot: Some(1),
                ..WindowConfig::default()
            },
        )
    }

    /// `entry` as the renderer's clear colour.
    fn as_clear(entry: kui_records::PaletteEntry) -> wgpu::Color {
        let [r, g, b, a] = entry.rgba.map(f64::from);
        wgpu::Color { r, g, b, a }
    }

    /// F-350: a write to the clear slot sets the clear colour and reports
    /// it once; a write elsewhere, or of the colour held, reports nothing;
    /// the last write covering the slot wins; the next frame clears to it.
    #[test]
    fn the_clear_colour_follows_the_last_write_to_its_slot() {
        let shared =
            DeviceShared::new(&DeviceOptions::default()).expect("test requires a Metal adapter");
        let dark = kui_types::Color::rgb(20, 24, 30);
        let dark_entry = kui_records::PaletteEntry::from_color(dark);
        let mut window = clear_slot_window(&shared, as_clear(dark_entry));
        let target = RetainedTarget::new(&shared, 16, 16);

        let mut held = FrameDelta::new();
        held.flags.insert(DeltaFlags::FULL);
        held.write_palette(1, &[dark_entry]).expect("palette");
        window.apply(&held);
        assert_eq!(window.take_clear_color_changed(), None, "the colour held");
        let _ = window.render(&target);

        let mut elsewhere = FrameDelta::new();
        elsewhere
            .write_palette(
                2,
                &[kui_records::PaletteEntry::from_color(kui_types::Color::RED)],
            )
            .expect("palette");
        window.apply(&elsewhere);
        assert_eq!(window.take_clear_color_changed(), None, "slot 2");
        assert_eq!(window.clear_color(), as_clear(dark_entry));

        let mid = kui_types::Color::rgb(100, 120, 140);
        let light = kui_types::Color::rgb(242, 245, 250);
        let light_entry = kui_records::PaletteEntry::from_color(light);
        let mut two = FrameDelta::new();
        two.write_palette(
            0,
            &[
                kui_records::PaletteEntry::default(),
                kui_records::PaletteEntry::from_color(mid),
            ],
        )
        .expect("palette");
        two.write_palette(1, &[light_entry]).expect("palette");
        window.apply(&two);
        assert_eq!(
            window.take_clear_color_changed(),
            Some(light),
            "the last write"
        );
        assert_eq!(window.take_clear_color_changed(), None, "taken once");
        assert_eq!(window.clear_color(), as_clear(light_entry));

        let report = window.render(&target);
        assert_eq!(report.outcome, Outcome::Full, "a palette write repaints");
        let pixels = target.read_pixels(&shared);
        assert_eq!(&pixels[0..4], &[light.b, light.g, light.r, 255]);
    }

    /// F-350: a translucent entry in the clear slot is refused.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "opaque palette entry")]
    fn a_translucent_clear_slot_entry_is_refused() {
        let shared =
            DeviceShared::new(&DeviceOptions::default()).expect("test requires a Metal adapter");
        let mut window = clear_slot_window(&shared, wgpu::Color::BLACK);
        let mut delta = FrameDelta::new();
        delta
            .write_palette(
                1,
                &[kui_records::PaletteEntry::from_color(
                    kui_types::Color::rgba(40, 50, 60, 128),
                )],
            )
            .expect("palette");
        window.apply(&delta);
    }

    /// F-350: a release build keeps the clear colour past a translucent
    /// entry and reports the entry once.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_release_build_keeps_the_clear_colour_past_a_translucent_entry() {
        let shared =
            DeviceShared::new(&DeviceOptions::default()).expect("test requires a Metal adapter");
        let mut window = clear_slot_window(&shared, wgpu::Color::BLACK);
        let before = window.clear_color();
        let mut delta = FrameDelta::new();
        delta
            .write_palette(
                1,
                &[kui_records::PaletteEntry::from_color(
                    kui_types::Color::rgba(40, 50, 60, 128),
                )],
            )
            .expect("palette");
        window.apply(&delta);
        assert_eq!(window.clear_color(), before);
        assert_eq!(window.take_clear_color_changed(), None);
        let (slot, alpha) = window.take_clear_slot_non_opaque().expect("reported");
        assert_eq!(slot, 1);
        assert!(alpha < 0.6);
        assert_eq!(window.take_clear_slot_non_opaque(), None);
    }

    /// A late readback's panic keeps the bound's own text first and says
    /// how far behind the GPU was against the upload ring's wait bound, or
    /// that it never finished the copy.
    #[test]
    fn a_late_readback_says_how_far_behind_the_gpu_was() {
        assert_eq!(
            late_readback_message(Ok(std::time::Duration::from_millis(3_240))),
            "the readback copy completes: Timeout; the copy was done 13.2 s into its wait, \
             8.2 s past the upload ring's 5 s wait bound (the readback's is 10 s)"
        );
        assert_eq!(
            late_readback_message(Err(wgpu::PollError::Timeout)),
            "the readback copy completes: Timeout; the copy was still not done 40.0 s into its \
             wait, 35.0 s past the upload ring's 5 s wait bound (the readback's is 10 s; Timeout)"
        );
    }

    /// F-1041: a readback's wait counts each gap between two looks whole up
    /// to the cap, and a stop of the process (a gap of 90 s) only the cap.
    #[test]
    fn a_readback_wait_counts_a_stop_as_one_gap() {
        let ms = std::time::Duration::from_millis;
        let mut wait = ReadbackWait::start();
        let from = wait.last;
        assert_eq!(wait.read_at(from + ms(20)), ms(20));
        assert_eq!(
            wait.read_at(from + ms(120)),
            ms(120),
            "a gap of the cap counts whole"
        );
        let resumed = from + ms(120) + std::time::Duration::from_secs(90);
        assert_eq!(wait.read_at(resumed), ms(220), "a stop counts the cap");
        assert_eq!(wait.read_at(resumed + ms(20)), ms(240));
        assert_eq!(
            wait.read_at(resumed),
            ms(240),
            "an earlier instant counts nothing"
        );
        assert_eq!(
            wait.read_at(resumed + ms(20)),
            ms(240),
            "nor does reading the latest instant again"
        );
    }

    /// F-1041: a readback's wait looks until a look finds the copy done,
    /// and past its bound takes one last look that waits for nothing before
    /// it gives up.
    #[test]
    fn a_readback_wait_gives_up_at_its_bound_after_a_last_look() {
        let ms = std::time::Duration::from_millis;
        let timeout = || Err(wgpu::PollError::Timeout);
        let mut looks = Vec::new();
        let begun = std::time::Instant::now();
        let never = ReadbackWait::start().until(ms(60), |most| {
            looks.push(most);
            std::thread::sleep(most.min(ms(5)));
            timeout()
        });
        assert!(matches!(never, Err(wgpu::PollError::Timeout)), "{never:?}");
        assert!(begun.elapsed() >= ms(60), "it waited out the bound");
        let (last, before) = looks.split_last().expect("looks");
        assert_eq!(
            *last,
            std::time::Duration::ZERO,
            "the last look waits for nothing"
        );
        assert!(
            !before.is_empty() && before.iter().all(|&most| most == READBACK_LOOK),
            "{looks:?}"
        );
        let at_last = ReadbackWait::start().until(ms(10), |most| {
            std::thread::sleep(most.min(ms(5)));
            if most.is_zero() { Ok(()) } else { timeout() }
        });
        assert!(
            at_last.as_ref().is_ok_and(|&waited| waited >= ms(10)),
            "a copy the last look finds done is done: {at_last:?}"
        );
        let mut looked = 0;
        let third = ReadbackWait::start().until(std::time::Duration::from_mins(1), |_| {
            looked += 1;
            if looked == 3 { Ok(()) } else { timeout() }
        });
        assert!(third.is_ok(), "{third:?}");
        assert_eq!(
            looked, 3,
            "it stops looking once a look finds the copy done"
        );
    }

    /// F-503: whether the device's newest finished submission advanced in a
    /// late readback's extra wait.
    #[test]
    fn a_late_readback_says_whether_the_gpu_advanced() {
        let at = |submitted, newest| Finished { submitted, newest };
        assert_eq!(
            late_progress(at(1210, Some(1203)), at(1215, Some(1208))),
            "the newest finished submission was #1203 of 1210 at the bound and #1208 of 1215 \
             after the extra wait: it advanced by 5"
        );
        assert_eq!(
            late_progress(at(1210, Some(1203)), at(1210, Some(1203))),
            "the newest finished submission was #1203 of 1210 at the bound and #1203 of 1210 \
             after the extra wait: it did not advance"
        );
        assert_eq!(
            late_progress(at(1300, None), at(1300, Some(1250))),
            "the newest finished submission was none of the newest 64 of 1300 at the bound \
             and #1250 of 1300 after the extra wait: it advanced"
        );
        assert_eq!(
            late_progress(at(1300, Some(1250)), at(1400, None)),
            "the newest finished submission was #1250 of 1300 at the bound and none of the \
             newest 64 of 1400 after the extra wait: not seen to advance"
        );
        assert_eq!(
            late_progress(at(1300, None), at(1300, None)),
            "the newest finished submission was none of the newest 64 of 1300 at the bound \
             and none of the newest 64 of 1300 after the extra wait: not seen to advance"
        );
    }

    /// F-503: a readback past a second logs one line naming its binary and
    /// test; a shorter one logs nothing.
    #[test]
    fn a_readback_past_a_second_logs_one_line() {
        assert_eq!(
            slow_readback(SLOW_READBACK),
            None,
            "a second is not past it"
        );
        assert_eq!(
            slow_readback(std::time::Duration::from_micros(1_234_567)).as_deref(),
            Some(
                "kui-render readback waited 1234.6 ms (kui_render, \
                 window::tests::a_readback_past_a_second_logs_one_line)\n"
            )
        );
    }

    /// F-503: a readback notes its wait (and so logs a slow one).
    #[test]
    fn a_readback_notes_its_wait() {
        let shared =
            DeviceShared::new(&DeviceOptions::default()).expect("test requires a Metal adapter");
        let target = RetainedTarget::new(&shared, 8, 8);
        drop(target.read_pixels(&shared));
        assert!(
            READBACKS.load(Ordering::Relaxed) >= 1,
            "the readback is noted"
        );
    }
}
