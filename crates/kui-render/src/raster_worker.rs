//! The raster worker: the one thread per device that turns glyph keys into
//! rasters (coverage, or RGBA texels) and puts them in the glyph atlas's
//! heap (`crate::atlas`).
//!
//! kui-render reaches no text crate, so the worker rasters through a
//! [`RasterSource`] its caller builds over the fonts (kui-app's, over
//! kui-text). The caller also spawns the thread (named `kui-raster`), sets
//! its QoS class (user-interactive: a frame thread may wait on it) and runs
//! [`RasterWorker::run`] on it. A worker dropped before it is stopped (it
//! never ran, or `run` unwound) detaches: windows stop waiting for first
//! uses, the first uses it took and did not place are queued again, and
//! another worker can be attached.
//!
//! - **Two queues.** First uses (a window's slot assigned to a key with
//!   no raster) come before prewarm ([`DeviceShared::prewarm_glyphs`]).
//!   The worker takes up to [`CHUNK`] first uses a time, or, with none
//!   queued, a few prewarm keys, so a first use waits for few rasters. A
//!   chunk that runs past [`CHUNK_BUDGET`] (slow rasters: a hostile
//!   colour face's, F-783) hands the keys it has not reached back to
//!   their queue, so a first use queued meanwhile waits for the raster in
//!   progress, not the chunk. A first use no slot wants any more by the
//!   time the worker reaches it goes behind prewarm, and no window waits
//!   on it.
//! - **A raster** goes from the source into the worker's own scratch,
//!   gains one empty (transparent) texel on every side, at its format's
//!   bytes per texel (so a turned or zoomed glyph's filtered edge falls to
//!   0 inside its box), then into a fresh heap block under the atlas's
//!   writer lock, fenced, and is marked resident.
//!   An empty raster (a space) is resident at once. A colour glyph the
//!   source could not draw, an unknown face, malformed texels, a raster
//!   past the heap or a source that panics (where panics unwind: the
//!   workspace's release profile aborts) leave the key unplaced for good,
//!   counted by reason: its slots draw nothing.
//! - **Windows** waiting on a raster are told as it is done
//!   (`crate::atlas`'s waits). After each chunk the worker calls the
//!   waker of every window that registered for a raster the chunk
//!   finished, once, outside every lock: the window's next frame lands
//!   it.
//! - **Off the frame path.** No frame waits for the worker except on a
//!   first use, once, bounded by the window's
//!   [`WindowConfig::first_use_wait`](crate::WindowConfig::first_use_wait).
//!   The worker allocates (the source's rasterizer, the scratch's growth,
//!   the key map's room), and reads the clock once a key, and at a chunk's
//!   start.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_records::{GlyphKeyBits, SlotFormat};

use crate::DeviceShared;
use crate::atlas::{GlyphRaster, GlyphUnplaced, GlyphWaiter};

/// The most keys the worker rasters between two looks at its queues, and
/// between two rounds of waker calls, within [`CHUNK_BUDGET`].
pub const CHUNK: usize = 32;

/// How long the worker rasters a chunk's keys before it looks at its
/// queues again (F-783).
///
/// Past it, the keys the chunk has not reached go back to their queue
/// (first uses to the backlog's top, prewarm keys to prewarm's front), the
/// windows owed a wake for its rasters are woken, and the next chunk takes
/// the first uses that came since, alone, so their windows are woken
/// before the rest is rastered. So a first use asked for after a chunk
/// was taken waits for the raster in progress and the rest of one budget,
/// never for a chunk of slow rasters: a colour bitmap's PNG at kui-text's
/// caps takes about 150 ms to decode, and 32 of them held the worker about
/// 4.8 s. One asked for in the same frame as slow ones, behind them, still
/// waits for each of them in turn. kui-text's rasterizer stops decoding a
/// face's colour bitmaps after a few slow decodes (timed by the thread CPU
/// clock its source gives it) or more failed ones, which bounds what one
/// hostile face costs a worker in all.
///
/// 4 ms: a chunk of trusted rasters at text sizes (32 of about 2-20 µs)
/// stays well under it, and a frame at 120 Hz is 8.3 ms. A chunk of large
/// trusted colour glyphs can pass it (32 Apple Color Emoji glyphs at 80 to
/// 160 px take about 9 to 12 ms): it is then cut, the keys it has not
/// reached handed back as above. A cut costs a take of the atlas lock and
/// the waker calls a chunk's end makes anyway.
pub const CHUNK_BUDGET: Duration = Duration::from_millis(4);

/// The bytes the worker keeps between glyphs in its raster scratch
/// ([`RasterOut::pixels`]): a 256 × 256 RGBA raster, past Apple Color
/// Emoji's largest strike (160 px), as kui-text's rasterizer keeps. A
/// larger raster's buffers give the rest back once it is placed (F-772).
const KEEP_RASTER_BYTES: usize = 256 * 256 * 4;

/// The bytes the worker keeps between glyphs in its padded copy: the same
/// raster with its 1-texel border.
const KEEP_PADDED_BYTES: usize = 258 * 258 * 4;

/// Clear `bytes` and give back their capacity past `keep`, when they grew
/// past it.
fn give_back(bytes: &mut Vec<u8>, keep: usize) {
    if bytes.capacity() > keep {
        bytes.clear();
        bytes.shrink_to(keep);
    }
}

/// What a [`RasterSource`] made of a glyph key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raster {
    /// w × h coverage bytes in [`RasterOut::pixels`], rows top to bottom,
    /// whose top-left is `bearing` from the glyph's whole device pixel (y
    /// down), as [`GlyphRaster`]'s.
    Coverage {
        /// w and h, device pixels.
        size: [u16; 2],
        /// The offset from the glyph's whole device pixel to the raster's
        /// top-left, x and y, y down.
        bearing: [i16; 2],
    },
    /// w × h RGBA texels in [`RasterOut::pixels`], four bytes each as
    /// [`SlotFormat::Rgba8`] stores them (straight alpha, sRGB-encoded),
    /// rows top to bottom, placed as [`Raster::Coverage`]'s.
    Rgba {
        /// w and h, device pixels.
        size: [u16; 2],
        /// The offset from the glyph's whole device pixel to the raster's
        /// top-left, x and y, y down.
        bearing: [i16; 2],
    },
    /// The glyph draws nothing (a space, or a face with no image for it).
    Empty,
    /// A colour glyph the source could not draw: counted, drawn as
    /// nothing.
    ColorFailed,
    /// The key names a face the source does not know, or whose font did
    /// not open.
    UnknownFace,
    /// The raster is past what a raster holds: w or h past `u16`, or a
    /// bearing past `i16`.
    TooLarge,
}

/// The worker's scratch for one raster: the source writes its texels
/// here. It keeps its capacity from glyph to glyph, up to a 256 × 256
/// RGBA raster's bytes.
#[derive(Debug, Default)]
pub struct RasterOut {
    /// The texels, as [`Raster::Coverage`] or [`Raster::Rgba`] describes
    /// them.
    pub pixels: Vec<u8>,
}

/// Turns a glyph key back into its raster: the fonts, on the worker's
/// thread. kui-app's is kui-text's raster faces and rasterizer.
pub trait RasterSource: Send {
    /// Raster the glyph `key` names into `out.pixels` (empty when it is
    /// called).
    fn rasterize(&mut self, key: GlyphKeyBits, out: &mut RasterOut) -> Raster;
}

/// A device's raster worker, to run on a thread of its own
/// ([`DeviceShared::raster_worker`]).
#[derive(Debug)]
pub struct RasterWorker {
    shared: Arc<DeviceShared>,
    /// Its attachment: what its stopper and its drop act on, so neither
    /// acts on a worker attached after it.
    id: u64,
    /// [`Self::run`] returned on a stop, which detached it already.
    stopped: bool,
}

impl Drop for RasterWorker {
    fn drop(&mut self) {
        if !self.stopped {
            self.shared.atlas.detach_worker(self.id);
        }
    }
}

/// Asks a device's raster worker to return ([`RasterWorker::stopper`]).
#[derive(Debug, Clone)]
pub struct RasterStop {
    shared: Arc<DeviceShared>,
    id: u64,
}

impl RasterStop {
    /// The worker returns from [`RasterWorker::run`] once its chunk is
    /// done; windows stop waiting for first uses. Queued keys stay queued
    /// for a worker attached later, which this does not stop.
    pub fn stop(&self) {
        self.shared.atlas.stop_worker(self.id);
    }
}

impl DeviceShared {
    /// The device's raster worker, to run on a thread of its own; `None`
    /// when the device has one already. From now on a window waits, once
    /// per first use, for the rasters its new glyphs need.
    pub fn raster_worker(self: &Arc<Self>) -> Option<RasterWorker> {
        self.atlas.attach_worker().map(|id| RasterWorker {
            shared: Arc::clone(self),
            id,
            stopped: false,
        })
    }

    /// Queue `keys` for the raster worker behind every first use: the
    /// glyphs a window will likely draw (its declared styles' printable
    /// ASCII), rastered before they are asked for. A key with an entry
    /// already is left. How many were queued. Off the frame path: it takes
    /// the atlas lock once per 256 keys (a frame's assignments wait for no
    /// more), and grows the key map as it needs.
    pub fn prewarm_glyphs(&self, keys: impl IntoIterator<Item = GlyphKeyBits>) -> u32 {
        self.atlas.prewarm(keys)
    }
}

impl RasterWorker {
    /// What stops this worker, from any thread.
    pub fn stopper(&self) -> RasterStop {
        RasterStop {
            shared: Arc::clone(&self.shared),
            id: self.id,
        }
    }

    /// The worker's thread did not get its QoS class: counted in
    /// [`crate::AtlasStats::qos_failures`].
    pub fn count_qos_failure(&self) {
        self.shared.atlas.count_qos_failure();
    }

    /// Raster and place queued keys with `source` until stopped
    /// ([`RasterStop::stop`]), waiting while its queues are empty.
    pub fn run<S: RasterSource>(mut self, mut source: S) {
        let atlas = &self.shared.atlas;
        let mut chunk = Vec::with_capacity(CHUNK);
        let mut out = RasterOut::default();
        let mut padded = Vec::new();
        let mut owed: Vec<Arc<GlyphWaiter>> = Vec::new();
        while atlas.next_chunk(&mut chunk, CHUNK) {
            let start = Instant::now();
            let mut reached = 0;
            let mut spent = Duration::ZERO;
            while reached < chunk.len() && spent < CHUNK_BUDGET {
                self.place(&mut source, chunk[reached], &mut out, &mut padded);
                reached += 1;
                spent = start.elapsed();
            }
            let ns = u64::try_from(spent.as_nanos()).unwrap_or(u64::MAX);
            atlas.chunk_done(reached as u64, ns, &chunk[reached..], &mut owed);
            chunk.clear();
        }
        self.stopped = true;
    }

    /// Raster `key` with `source` and put it in the heap, or leave it
    /// unplaced: counted either way. Its scratch and padded copy give back
    /// what a large raster grew past [`KEEP_RASTER_BYTES`] and
    /// [`KEEP_PADDED_BYTES`].
    fn place<S: RasterSource>(
        &self,
        source: &mut S,
        key: GlyphKeyBits,
        out: &mut RasterOut,
        padded: &mut Vec<u8>,
    ) {
        out.pixels.clear();
        let Ok(raster) = catch_unwind(AssertUnwindSafe(|| source.rasterize(key, out))) else {
            self.shared.atlas.fail(key, GlyphUnplaced::RasterFailed);
            return;
        };
        let placed = match raster {
            Raster::Empty => self.fill(
                key,
                &GlyphRaster {
                    size: [0, 0],
                    bearing: [0, 0],
                    format: SlotFormat::Coverage,
                    pixels: &[],
                },
            ),
            Raster::ColorFailed => Err(GlyphUnplaced::ColorFailed),
            Raster::UnknownFace => Err(GlyphUnplaced::UnknownFace),
            Raster::TooLarge => Err(GlyphUnplaced::TooLarge),
            Raster::Coverage { size, bearing } | Raster::Rgba { size, bearing } => {
                let format = if matches!(raster, Raster::Rgba { .. }) {
                    SlotFormat::Rgba8
                } else {
                    SlotFormat::Coverage
                };
                let raster = GlyphRaster {
                    size,
                    bearing,
                    format,
                    pixels: &out.pixels,
                };
                // A raster past the whole heap is refused before it is
                // copied into the pad (4 bytes a texel for RGBA).
                if past_heap(&raster, self.shared.atlas.heap_bytes()) {
                    Err(GlyphUnplaced::TooLarge)
                } else {
                    pad(&raster, padded).and_then(|raster| self.fill(key, &raster))
                }
            }
        };
        // `fill` counts its own refusals; a refusal before it is counted
        // here (a key `fill` unplaced is left as it is).
        if let Err(reason) = placed {
            self.shared.atlas.fail(key, reason);
        }
        give_back(&mut out.pixels, KEEP_RASTER_BYTES);
        give_back(padded, KEEP_PADDED_BYTES);
    }

    /// Put `raster` in the heap for `key` (`crate::atlas`'s `fill`).
    fn fill(&self, key: GlyphKeyBits, raster: &GlyphRaster<'_>) -> Result<(), GlyphUnplaced> {
        self.shared.atlas.fill(&self.shared, key, raster)
    }
}

/// `raster` as the raster worker puts it in the heap, in `padded`.
///
/// It gets one empty texel on every side; an empty raster stays as it is.
/// The bench's stand-in rasters go through it, so they cost the GPU what
/// the worker's do.
#[cfg(feature = "testing")]
pub fn pad_raster<'a>(
    raster: &GlyphRaster<'_>,
    padded: &'a mut Vec<u8>,
) -> Result<GlyphRaster<'a>, GlyphUnplaced> {
    pad(raster, padded)
}

/// Whether `raster`, padded, is past a heap of `heap` bytes: it could
/// never be placed.
fn past_heap(raster: &GlyphRaster<'_>, heap: u64) -> bool {
    padded_bytes(raster) > heap
}

/// The bytes `raster` holds once padded ([`pad`]): (w + 2) × (h + 2)
/// texels at its format's bytes per texel; 0 for an empty raster.
fn padded_bytes(raster: &GlyphRaster<'_>) -> u64 {
    let [w, h] = raster.size.map(u64::from);
    if w == 0 || h == 0 {
        return 0;
    }
    (w + 2) * (h + 2) * u64::from(raster.format.bytes_per_texel())
}

/// `raster`, w × h texels at `bearing`, with one empty (all-zero) texel on
/// every side, in `padded`: (w + 2) × (h + 2) texels at `bearing` less one
/// each way, at the format's bytes per texel. An empty raster (w or h 0)
/// stays as it is, with no bytes.
fn pad<'a>(
    raster: &GlyphRaster<'_>,
    padded: &'a mut Vec<u8>,
) -> Result<GlyphRaster<'a>, GlyphUnplaced> {
    let GlyphRaster {
        size,
        bearing,
        format,
        pixels,
    } = *raster;
    let texel = format.bytes_per_texel() as usize;
    let [w, h] = size.map(usize::from);
    if pixels.len() != w * h * texel {
        return Err(GlyphUnplaced::Malformed);
    }
    if w == 0 || h == 0 {
        return Ok(GlyphRaster {
            size,
            bearing,
            format,
            pixels: &[],
        });
    }
    let (Some(width), Some(height), Some(left), Some(top)) = (
        size[0].checked_add(2),
        size[1].checked_add(2),
        bearing[0].checked_sub(1),
        bearing[1].checked_sub(1),
    ) else {
        return Err(GlyphUnplaced::TooLarge);
    };
    let (line, stride) = (w * texel, (w + 2) * texel);
    padded.clear();
    padded.resize(stride * (h + 2), 0);
    for (row, bytes) in pixels.chunks_exact(line).enumerate() {
        let at = (row + 1) * stride + texel;
        padded[at..at + line].copy_from_slice(bytes);
    }
    Ok(GlyphRaster {
        size: [width, height],
        bearing: [left, top],
        format,
        pixels: padded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad_of<'a>(
        size: [u16; 2],
        bearing: [i16; 2],
        format: SlotFormat,
        pixels: &[u8],
        padded: &'a mut Vec<u8>,
    ) -> Result<GlyphRaster<'a>, GlyphUnplaced> {
        let raster = GlyphRaster {
            size,
            bearing,
            format,
            pixels,
        };
        pad(&raster, padded)
    }

    /// A padded raster's bytes: its texels with the pad, at 1 byte a
    /// coverage texel and 4 an RGBA one; none for an empty raster, and no
    /// wrap at the largest sides. One exactly the heap's size passes; one
    /// byte over is past it.
    #[test]
    fn a_raster_s_padded_bytes_count_the_pad_and_its_format() {
        let raster = |size: [u16; 2], format| GlyphRaster {
            size,
            bearing: [0, 0],
            format,
            pixels: &[],
        };
        let (coverage, rgba) = (SlotFormat::Coverage, SlotFormat::Rgba8);
        assert_eq!(padded_bytes(&raster([3, 2], coverage)), 5 * 4);
        assert_eq!(padded_bytes(&raster([3, 2], rgba)), 5 * 4 * 4);
        for size in [[0, 7], [7, 0], [0, 0]] {
            assert_eq!(padded_bytes(&raster(size, rgba)), 0, "{size:?}");
        }
        let side = u64::from(u16::MAX) + 2;
        assert_eq!(padded_bytes(&raster([u16::MAX; 2], rgba)), side * side * 4);
        let emoji = raster([40, 38], rgba);
        let bytes = 42 * 40 * 4;
        assert!(!past_heap(&emoji, bytes), "exactly the heap");
        assert!(past_heap(&emoji, bytes - 1), "one byte over");
        assert!(!past_heap(&raster([40, 38], coverage), bytes / 4));
    }

    #[test]
    fn a_raster_gains_one_empty_texel_on_every_side() {
        let mut padded = Vec::new();
        let coverage = SlotFormat::Coverage;
        let raster = pad_of([3, 2], [4, -9], coverage, &[1, 2, 3, 4, 5, 6], &mut padded).unwrap();
        assert_eq!(raster.size, [5, 4]);
        assert_eq!(raster.bearing, [3, -10], "its texels keep their pixels");
        assert_eq!(raster.format, coverage);
        #[rustfmt::skip]
        let expected = [
            0, 0, 0, 0, 0,
            0, 1, 2, 3, 0,
            0, 4, 5, 6, 0,
            0, 0, 0, 0, 0,
        ];
        assert_eq!(raster.pixels, expected);
    }

    #[test]
    fn an_rgba_raster_gains_one_transparent_texel_of_four_bytes_on_every_side() {
        let mut padded = Vec::new();
        // 2 × 1 texels: opaque red, half-transparent blue.
        let texels = [255, 0, 0, 255, 0, 0, 255, 128];
        let rgba = SlotFormat::Rgba8;
        let raster = pad_of([2, 1], [-1, -3], rgba, &texels, &mut padded).unwrap();
        assert_eq!((raster.size, raster.bearing), ([4, 3], [-2, -4]));
        assert_eq!(raster.format, rgba);
        #[rustfmt::skip]
        let expected = [
            0, 0, 0, 0,   0, 0, 0, 0,     0, 0, 0, 0,     0, 0, 0, 0,
            0, 0, 0, 0,   255, 0, 0, 255, 0, 0, 255, 128, 0, 0, 0, 0,
            0, 0, 0, 0,   0, 0, 0, 0,     0, 0, 0, 0,     0, 0, 0, 0,
        ];
        assert_eq!(raster.pixels, expected, "whole texels, rows of 4 × 4 bytes");
        // The same bytes as coverage are 8 × 1 texels: another raster.
        let coverage = pad_of([8, 1], [-1, -3], SlotFormat::Coverage, &texels, &mut padded);
        assert_eq!(coverage.map(|r| r.size), Ok([10, 3]));
    }

    #[test]
    fn an_empty_or_malformed_or_huge_raster_gains_nothing() {
        let mut padded = vec![9; 4];
        let coverage = SlotFormat::Coverage;
        let empty = pad_of([0, 12], [1, 2], coverage, &[], &mut padded).unwrap();
        assert_eq!(
            (empty.size, empty.bearing, empty.pixels),
            ([0, 12], [1, 2], &[][..])
        );
        let rgba = pad_of([3, 0], [1, 2], SlotFormat::Rgba8, &[], &mut padded).unwrap();
        assert_eq!((rgba.size, rgba.format), ([3, 0], SlotFormat::Rgba8));
        assert_eq!(
            pad_of([2, 2], [0, 0], coverage, &[1, 2, 3], &mut padded),
            Err(GlyphUnplaced::Malformed)
        );
        assert_eq!(
            pad_of([2, 2], [0, 0], SlotFormat::Rgba8, &[7; 4], &mut padded),
            Err(GlyphUnplaced::Malformed),
            "an RGBA raster of one byte a texel"
        );
        assert_eq!(
            pad_of(
                [u16::MAX, 1],
                [0, 0],
                coverage,
                &vec![0; usize::from(u16::MAX)],
                &mut padded
            ),
            Err(GlyphUnplaced::TooLarge)
        );
        assert_eq!(
            pad_of([1, 1], [i16::MIN, 0], coverage, &[7], &mut padded),
            Err(GlyphUnplaced::TooLarge),
            "a bearing past i16"
        );
    }

    /// Rasters every key as an opaque RGBA square of `side` texels.
    struct Squares {
        side: u16,
    }

    impl RasterSource for Squares {
        fn rasterize(&mut self, _: GlyphKeyBits, out: &mut RasterOut) -> Raster {
            let texels = usize::from(self.side) * usize::from(self.side);
            out.pixels.resize(texels * 4, 255);
            Raster::Rgba {
                size: [self.side; 2],
                bearing: [0, 0],
            }
        }
    }

    /// F-772's give-back: once a raster past [`KEEP_RASTER_BYTES`] is
    /// placed, the worker's scratch holds at most that and its padded copy
    /// at most [`KEEP_PADDED_BYTES`]; a raster of at most 256 × 256 keeps
    /// its buffers' capacity for the next glyph, its padded copy included.
    #[test]
    fn a_large_raster_s_scratch_is_given_back_once_placed() {
        let shared = DeviceShared::new(&crate::DeviceOptions::default())
            .expect("test requires a Metal adapter");
        let worker = shared.raster_worker().expect("the device's first worker");
        let key = GlyphKeyBits::from_words([1, 2, 3, 4]);
        let (mut out, mut padded) = (RasterOut::default(), Vec::new());
        let place = |side: u16, out: &mut RasterOut, padded: &mut Vec<u8>| {
            worker.place(&mut Squares { side }, key, out, padded);
            [out.pixels.capacity(), padded.capacity()]
        };
        // 128 × 128 RGBA, 66 KiB padded: kept.
        let [pixels, pad] = place(128, &mut out, &mut padded);
        assert!(
            pixels >= 128 * 128 * 4 && pad >= 130 * 130 * 4,
            "{pixels}, {pad}"
        );
        // 300 × 300 RGBA, 352 KiB: given back.
        let [pixels, pad] = place(300, &mut out, &mut padded);
        assert!(
            pixels <= KEEP_RASTER_BYTES && pad <= KEEP_PADDED_BYTES,
            "{pixels}, {pad}"
        );
        // 256 × 256 RGBA, 258 × 258 padded: kept whole.
        let [pixels, pad] = place(256, &mut out, &mut padded);
        assert!(
            pixels >= 256 * 256 * 4 && pad >= 258 * 258 * 4,
            "{pixels}, {pad}"
        );
        let [pixels, pad] = place(128, &mut out, &mut padded);
        assert!(
            pixels >= 128 * 128 * 4 && pad >= 130 * 130 * 4,
            "{pixels}, {pad}"
        );
    }
}
