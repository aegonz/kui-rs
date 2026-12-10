//! The glyph atlas: the device's one heap of glyph rasters, which every
//! window draws from, the map from a glyph's key to its raster, each
//! window's slot table into it ([`SlotTable`]), and the queues the raster
//! worker serves (`crate::raster_worker`).
//!
//! - **The heap** is one storage buffer of `u32` words at
//!   `bindings::GLYPH_HEAP`, made whole with the device (4 MB by default,
//!   [`DEFAULT_HEAP_BYTES`]). A glyph's raster is one block of w × h
//!   texels, rows top to bottom, in its [`SlotFormat`]: coverage is one
//!   byte a texel, four to a word, low byte first; RGBA is one word a
//!   texel. Blocks are 16-byte aligned, so no two glyphs share a word
//!   (`heap`). On the mapped route the heap is a persistently mapped buffer
//!   written in place, at most 64 KB a time under its guard; on the
//!   degraded route it is written with `queue.write_buffer`.
//! - **Room** is taken from free heap space first, whatever the format.
//!   With none, a CLOCK sweep evicts resident entries no window shows.
//!   The RGBA budget ([`crate::DeviceOptions::rgba_budget_bytes`], a
//!   quarter of the heap by default) orders that sweep and never refuses a
//!   raster: while the RGBA blocks, the new raster's included, hold more
//!   than the budget, the sweep evicts RGBA entries first, so colour
//!   glyphs churning evict colour glyphs before cached text. A raster of
//!   either format is unplaced for room only when everything resident is
//!   shown, waited for or in flight ([`GlyphUnplaced::AtlasFull`]).
//! - **The key map**: one mutex over the map from a glyph's key
//!   ([`GlyphKeyBits`]) to its entry: its state (queued for the raster
//!   worker, being written, resident, or never placed), where its raster
//!   is, its size and bearing, how many window slots show or wait for it,
//!   and which windows wait for it. A key carries its font library's tag,
//!   so a library that loads a font (a new tag) is a new key space: its
//!   glyphs are entries of their own. The map, the entries and the
//!   first-use queue keep room for twice the glyph slots ([`ROOM`]), which
//!   the worker restores after each chunk, so a frame's new keys grow none
//!   of them (one that does is counted, [`AtlasStats::frame_grows`]).
//! - **Requests.** A window slot assigned to a key with no entry makes
//!   one, queued for the worker's first-use queue, under the lock the
//!   window takes for its assignments ([`AtlasState::request`]). Prewarm
//!   queues entries behind every first use; a prewarmed entry a window
//!   waits on before the worker reached it joins the first-use queue too.
//!   The worker takes the first uses that came since its last chunk
//!   first, then those earlier chunks left (the latest chunk's first), so
//!   a backlog does not hold up what windows ask for now; a queued entry
//!   in the backlog, asked for again, is queued again with the newest.
//! - **Writers.** The raster worker, and the test fill
//!   ([`crate::DeviceShared::fill_glyph`], `testing`). A writer holds the
//!   writer lock from taking the block to marking it resident (the state
//!   lock is taken inside it, never the other way), so a second writer of
//!   the same key finds it resident or unplaced, never half written. A
//!   raster goes into a fresh block outside the state lock, then a
//!   `fence(SeqCst)` (on x86-64 an `mfence`, which drains the
//!   write-combining buffers a mapped buffer's stores sit in), then it is
//!   marked resident under the lock. A frame thread that finds the entry
//!   resident takes the same lock after that, so the bytes are written
//!   before it names them in its slot table, and before its submission
//!   reads them. No frame thread writes the heap or takes the writer lock,
//!   unless it drops a raster worker that never ran (which detaches it).
//! - **Waits** (`wait`). Each window that waits on rasters holds one bit
//!   of an entry's waiters. When an entry is done (resident, or never
//!   placed) its waiting windows are told under the lock: each one's
//!   landed flag is set, one inside its first-use wait is woken once
//!   nothing it waits on is left, and one registered for the rest is owed
//!   one call of its waker, made after the writer's chunk, outside the
//!   lock.
//!
//! A raster that cannot be placed (the heap is full, it is larger than the
//! heap, the raster source could not draw it as a colour glyph (counted
//! [`GlyphUnplaced::ColorFailed`]), its face is unknown) is counted once
//! and its entry says so: every slot assigned to it draws nothing, with no
//! retry. An RGBA raster is placed and shown as RGBA, and draws on the
//! colour pipeline.

mod heap;
mod slots;
mod wait;

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::atomic::{Ordering, fence};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use kui_records::{GLYPH_SLOTS, GlyphKeyBits, SlotFormat};

use crate::device::{DeviceShared, LockWaits, SubmissionEpochs, lock_counted};
use crate::upload::UploadRoute;
use crate::upload::mapped::MappedSlab;
use heap::HeapAlloc;

pub use slots::GlyphStats;
pub(crate) use slots::SlotTable;
pub(crate) use wait::GlyphWaiter;
use wait::WindowWait;

/// The glyph heap's size when [`crate::DeviceOptions`] names none: 4 MB.
/// A 13 px ASCII set takes about 10 KB at 1x and 40 KB at 2x; the prewarm
/// of ten declared styles is about 3,800 rasters.
pub const DEFAULT_HEAP_BYTES: u64 = 4 << 20;

/// Free entries the key map, the entry list and the first-use queue keep
/// room for: twice the glyph slots, so a frame's assignments (at most one
/// new key a slot) make their entries without growing any of them.
const ROOM: usize = 2 * GLYPH_SLOTS as usize;

/// The most keys [`GlyphAtlas::prewarm`] queues under one take of the
/// atlas lock: a frame's assignments wait for no more.
const PREWARM_BATCH: usize = 256;

/// The most prewarm keys the worker rasters between two looks at the
/// first-use queue: a first use queued meanwhile waits for these at most
/// (a few rasters, well inside a window's first-use wait), or, past the
/// worker's time budget, for the one in progress
/// ([`crate::raster_worker::CHUNK_BUDGET`]).
const PREWARM_CHUNK: usize = 4;

/// The most queued ids the worker looks at under one take of the atlas
/// lock, those it skips or puts behind prewarm included (a fling can
/// leave thousands of first uses no slot wants). This bounds each take,
/// not a frame's wait: the worker takes the lock again at once, and std's
/// mutex does not hand it to a waiting thread.
const SWEEP: usize = 256;

/// Maximum prewarm queue depth under which abandoned first-use requests
/// are demoted to idle prewarm (provided the heap is also below half
/// capacity). Past this budget, abandoned first uses are dropped cleanly
/// instead of rastered at idle so a long fling cannot fill the glyph heap.
const ABANDONED_PREWARM_CAP: usize = 512;

/// [`Entry::turn`]: not queued as a first use (never, or put behind
/// prewarm).
const NO_TURN: u32 = 0;

/// [`Entry::turn`]: taken into a chunk by the worker, not written yet.
const TAKEN: u32 = u32::MAX;

/// Entries the key map holds room for when the device is made for a heap
/// of `bytes`: one for every 512 heap bytes (8,192 for the default heap;
/// a 13 px Latin glyph takes about 100 bytes at 1x and 400 at 2x), from
/// [`ROOM`] to 65,536 (about 4 MB of map and entries). More grow the map,
/// on the worker's thread.
fn reserved_entries(bytes: u64) -> usize {
    usize::try_from(bytes / 512)
        .unwrap_or(usize::MAX)
        .clamp(ROOM, 65_536)
}

/// The RGBA budget when [`crate::DeviceOptions`] names none: this share of
/// the heap (a quarter: 1 MiB of the default heap, about 330 colour glyphs
/// of 13 pt at 2x).
const DEFAULT_RGBA_SHARE: u64 = 4;

/// The RGBA budget of a heap of `heap_bytes` when none is named.
pub(crate) const fn default_rgba_budget(heap_bytes: u64) -> u64 {
    heap_bytes / DEFAULT_RGBA_SHARE
}

/// A glyph's raster, as a rasterizer gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRaster<'a> {
    /// w and h, device pixels.
    pub size: [u16; 2],
    /// The offset from the glyph's whole device pixel to the raster's
    /// top-left, x and y, y down, device pixels.
    pub bearing: [i16; 2],
    /// What its texels are: one byte of coverage, or four of RGBA.
    pub format: SlotFormat,
    /// w × h texels, rows top to bottom, at the format's
    /// [`SlotFormat::bytes_per_texel`].
    pub pixels: &'a [u8],
}

/// The bytes a w × h raster of `format` takes: in `u64`, so no size
/// overflows it.
fn raster_bytes(size: [u16; 2], format: SlotFormat) -> u64 {
    u64::from(size[0]) * u64::from(size[1]) * u64::from(format.bytes_per_texel())
}

/// The heap bytes `entry`'s block takes: its raster's bytes rounded up to
/// whole units (a placed raster's bytes fit a `u32`), 0 for none.
fn block_of(entry: &Entry) -> u32 {
    u32::try_from(raster_bytes(entry.size, entry.format))
        .ok()
        .and_then(HeapAlloc::block_bytes)
        .unwrap_or(0)
}

/// Why a glyph's raster is not in the atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphUnplaced {
    /// The heap had no room left for it.
    AtlasFull,
    /// It is larger than the whole heap.
    TooLarge,
    /// Its texels are not w × h × the format's bytes per texel.
    Malformed,
    /// The heap could not be written: the device is lost.
    Lost,
    /// The raster source could not draw a colour glyph (an image it does
    /// not read, or one that does not decode).
    ColorFailed,
    /// The raster source knows no face for it, or its face did not open.
    UnknownFace,
    /// The raster source failed on it (it panicked).
    RasterFailed,
}

impl std::fmt::Display for GlyphUnplaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::AtlasFull => "the glyph heap is full",
            Self::TooLarge => "the glyph is larger than the glyph heap",
            Self::Malformed => "the raster is not width x height texels of its format",
            Self::Lost => "the device is lost",
            Self::ColorFailed => "the raster source could not draw the colour glyph",
            Self::UnknownFace => "the raster source knows no face for the glyph",
            Self::RasterFailed => "the raster source failed on the glyph",
        })
    }
}

impl std::error::Error for GlyphUnplaced {}

/// The device's glyph atlas, cumulative counters and gauges.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AtlasStats {
    /// Gauge: glyphs with an entry, queued, being written, resident or
    /// unplaced.
    pub entries: u32,
    /// Gauge: of those, the ones queued for the raster worker.
    pub queued: u32,
    /// Gauge: of those, the resident ones.
    pub resident: u32,
    /// Gauge: entries at least one window's slot shows or waits for.
    pub referenced: u32,
    /// Gauge: heap bytes the blocks hold.
    pub heap_used: u64,
    /// The heap's size in bytes.
    pub heap_bytes: u64,
    /// Gauge: of the resident entries, those holding an RGBA block.
    pub color_resident: u32,
    /// Gauge: heap bytes their blocks hold.
    pub color_bytes: u64,
    /// The RGBA budget in bytes: past it, evictions take RGBA blocks
    /// first.
    pub rgba_budget: u64,
    /// Entries a window's first use made: a slot assigned to a key with
    /// none.
    pub first_use: u64,
    /// Entries prewarm made.
    pub prewarmed: u64,
    /// First uses no slot wanted any more when the worker reached them:
    /// queued behind prewarm while within budget, or dropped past it.
    pub abandoned: u64,
    /// Abandoned first uses dropped past the fling budget instead of
    /// queued for idle rastering.
    pub abandoned_dropped: u64,
    /// Resident glyphs evicted on demand (CLOCK sweep or trim) to reclaim
    /// heap space.
    pub evicted: u64,
    /// Rasters the worker asked its source for, empty and failed ones
    /// included.
    pub rastered: u64,
    /// Nanoseconds the worker spent rastering and writing, in all.
    pub raster_ns: u64,
    /// Chunks the worker's time budget ended early
    /// ([`crate::RASTER_CHUNK_BUDGET`]): the keys they had not reached went
    /// back to their queue.
    pub budget_cuts: u64,
    /// Rasters written into the heap.
    pub rasters: u64,
    /// Their bytes (one a coverage texel, four an RGBA texel).
    pub raster_bytes: u64,
    /// Glyphs not placed because the heap was full.
    pub atlas_full: u64,
    /// Glyphs not placed because they are larger than the heap.
    pub too_large: u64,
    /// Rasters refused as malformed.
    pub malformed: u64,
    /// Rasters whose heap write failed (a lost device).
    pub lost: u64,
    /// Colour glyphs not placed because the raster source could not draw
    /// them (drawn as nothing).
    pub color_failed: u64,
    /// Glyphs not placed because the raster source knew no face for them.
    pub unknown_face: u64,
    /// Glyphs not placed because the raster source panicked on them.
    pub raster_failed: u64,
    /// Times a frame thread grew the key map, the entry list or the
    /// first-use queue (an allocation on a frame): more new keys between
    /// two of the worker's chunks than the room they keep (twice the glyph
    /// slots).
    pub frame_grows: u64,
    /// Times the raster worker's thread did not get its QoS class.
    pub qos_failures: u64,
}

/// An entry's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Waiting for a writer: slots assigned to it wait.
    Queued,
    /// Its block is being written: slots assigned to it wait.
    Writing,
    /// Its raster is in the heap.
    Resident,
    /// It has no raster, and never will, for this reason.
    Unplaced(GlyphUnplaced),
    /// Removed from the key map (evicted or dropped while abandoned),
    /// waiting for remaining stale queue copies (`queued_copies`) to drain
    /// before its entry index enters `free_entries`.
    Evicted,
    /// Recycled entry index sitting on `free_entries`.
    Free,
}

/// One glyph's place in the atlas.
#[derive(Debug, Clone, Copy)]
struct Entry {
    key: GlyphKeyBits,
    state: State,
    /// Outstanding copies of this entry's index sitting in `first_use`,
    /// `backlog`, or `prewarm`. An evicted/dropped entry transitions to
    /// [`State::Free`] only once this reaches 0, preventing index aliasing.
    queued_copies: u16,
    /// The raster's heap byte offset.
    location: u32,
    size: [u16; 2],
    bearing: [i16; 2],
    /// Its texels' format: what a slot table tells the shader, and how
    /// many bytes its block holds.
    format: SlotFormat,
    /// Window slots that show it or wait for it.
    refs: u32,
    /// The windows waiting for it, one bit each (`wait`).
    waiters: u64,
    /// Where its first use is: [`NO_TURN`], [`TAKEN`], or the turn
    /// ([`AtlasState::turn`]) its id was last pushed onto the first-use
    /// queue in. An older turn means the id went to the backlog: asked for
    /// again, it is pushed again with the newest, and the worker skips the
    /// copy it reaches second (the entry taken or put behind prewarm by
    /// then).
    turn: u32,
}

const _: () = assert!(size_of::<Entry>() == 48, "an entry is 48 bytes");

/// Dense bitset over entry indices (`0..entries.len()`) for O(N / 64)
/// CLOCK sweeps using `trailing_zeros`.
#[derive(Debug, Default)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn with_bit_capacity(bits: usize) -> Self {
        Self {
            words: Vec::with_capacity(bits.div_ceil(64)),
        }
    }

    fn reserve_bits(&mut self, total_bits: usize) {
        let need = total_bits.div_ceil(64);
        if self.words.capacity() < need {
            self.words.reserve(need - self.words.len());
        }
    }

    #[inline]
    fn ensure_len(&mut self, bits: usize) {
        let need = bits.div_ceil(64);
        if self.words.len() < need {
            self.words.resize(need, 0);
        }
    }

    #[inline]
    fn set(&mut self, id: u32) {
        let word = (id / 64) as usize;
        let bit = id % 64;
        self.words[word] |= 1u64 << bit;
    }

    #[inline]
    fn clear(&mut self, id: u32) {
        let word = (id / 64) as usize;
        let bit = id % 64;
        self.words[word] &= !(1u64 << bit);
    }

    #[inline]
    fn get(&self, id: u32) -> bool {
        let word = (id / 64) as usize;
        let bit = id % 64;
        self.words
            .get(word)
            .is_some_and(|w| (w & (1u64 << bit)) != 0)
    }

    #[inline]
    const fn word_count(&self) -> usize {
        self.words.len()
    }

    /// Word `w`, 0 past the words it holds: for a set grown only as bits
    /// are set.
    #[inline]
    fn word(&self, w: usize) -> u64 {
        self.words.get(w).copied().unwrap_or(0)
    }
}

/// An evicted heap block whose GPU memory may still be read by submissions
/// up to `submission`, queued for deferred [`HeapAlloc::free`].
#[derive(Debug, Clone, Copy)]
struct DeferredFree {
    offset: u32,
    bytes: u32,
    submission: u64,
}

/// Outcome of an explicit on-demand [`AtlasState::trim`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrimReport {
    pub(crate) evicted: u32,
    pub(crate) freed_bytes: u64,
    pub(crate) deferred_bytes: u64,
}

/// What a slot assigned to a key shows, found under the atlas lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// Entry `id`'s raster: at `location` in the heap, `size`, `bearing`
    /// and `format` as [`GlyphRaster`]'s.
    Resident {
        id: u32,
        location: u32,
        size: [u16; 2],
        bearing: [i16; 2],
        format: SlotFormat,
    },
    /// Entry `id`, not in the heap yet.
    Pending { id: u32 },
    /// Never placed: drawn as nothing.
    Unplaced,
}

/// A glyph key's hash: the four words mixed once, as two `u64`s. The
/// map's hasher only carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MapKey(GlyphKeyBits);

impl Hash for MapKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let [a, b, c, d] = self.0.words();
        let low = (u64::from(a) | u64::from(b) << 32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let high = (u64::from(c) | u64::from(d) << 32).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
        state.write_u64(low ^ high.rotate_left(29));
    }
}

/// Carries [`MapKey`]'s hash, with a final mix so the map's low and high
/// bits both depend on every word.
#[derive(Debug, Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        let x = self.0 ^ (self.0 >> 31);
        x.wrapping_mul(0x94d0_49bb_1331_11eb) ^ (x >> 29)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
}

/// What the atlas lock guards.
#[derive(Debug)]
pub(crate) struct AtlasState {
    map: HashMap<MapKey, u32, BuildHasherDefault<KeyHasher>>,
    entries: Vec<Entry>,
    /// Dense bitset: bit `id` is set iff entry `id` is `State::Resident`
    /// and holds a non-empty block in [`Self::alloc`].
    resident_bits: BitSet,
    /// Dense bitset: bit `id` is set whenever a window assigns, lands, or
    /// releases entry `id` (second-chance CLOCK bit).
    referenced_bits: BitSet,
    /// Dense bitset: bit `id` is set iff `entries[id].refs > 0`.
    pinned_bits: BitSet,
    /// Dense bitset: bit `id` is set iff entry `id` is in `resident_bits`
    /// and its block is RGBA. Its room is kept as the others' is, but its
    /// length grows only as a bit is set (by a writer), so a frame's new
    /// entries touch it not at all: a word past its end reads 0.
    color_bits: BitSet,
    /// The RGBA budget in bytes ([`AtlasStats::rgba_budget`]).
    rgba_budget: u64,
    /// Dense bitset: bit `id` is set once any window's GPU slot table has
    /// referenced entry `id`, so freeing it respects `release_submission`.
    gpu_visible_bits: BitSet,
    /// Submission epoch at which entry `id` was last unpinned (`refs` 1 -> 0).
    release_submission: Vec<u64>,
    /// Recycled [`State::Free`] entry indices ready for reuse by [`Self::add`].
    free_entries: Vec<u32>,
    /// Evicted heap blocks waiting for in-flight GPU submissions to complete.
    deferred_frees: Vec<DeferredFree>,
    /// Total bytes currently held in [`Self::deferred_frees`].
    deferred_free_bytes: u64,
    /// Shared device-wide submission/completion epochs written under
    /// `DeviceShared`'s maintain lock.
    epochs: Arc<SubmissionEpochs>,
    /// Latest GPU submission epoch recorded on the device.
    current_submission: u64,
    /// Highest GPU submission epoch known complete.
    completed_submission: u64,
    /// Number of entries currently in `State::Unplaced(GlyphUnplaced::AtlasFull)`.
    /// Zero on steady frames, gating `clear_atlas_full_entries` at O(1).
    atlas_full_entries: u32,
    /// Monotonic counter bumped whenever heap space becomes free or newly
    /// reclaimable, so transient `AtlasFull` entries recover on retry.
    space_epoch: u64,
    /// Value of [`Self::space_epoch`] when the newest `AtlasFull` entry was
    /// recorded.
    last_atlas_full_epoch: u64,
    /// Word cursor where the next CLOCK sweep resumes.
    clock_word: usize,
    /// Word cursor where the next RGBA-first sweep resumes.
    color_clock_word: usize,
    alloc: HeapAlloc,
    stats: AtlasStats,
    /// Entries a window waits on that came since the worker's last chunk,
    /// oldest first; each is pushed once a turn ([`Entry::turn`]). The
    /// worker serves them before [`Self::backlog`].
    first_use: VecDeque<u32>,
    /// First uses earlier chunks left (more came than a chunk holds), as a
    /// stack: popped from its end, which holds the latest chunk's
    /// leftovers, each chunk's pushed in reverse so they pop in their own
    /// order. A backlog does not hold up what windows ask for after it, so
    /// the glyphs that stay on screen longest land first in a fast scroll.
    /// Only the worker's thread touches it (and a detach).
    backlog: Vec<u32>,
    /// The first-use queue's turn: it moves on each time a chunk leaves
    /// first uses to the backlog. Never [`NO_TURN`] or [`TAKEN`].
    turn: u32,
    /// The worker's time budget cut a chunk and handed first uses back
    /// ([`Self::give_back`]): the backlog's length with them on it. The
    /// first uses that came since (on the first-use queue, or deferred
    /// above this mark) are chunks of their own, however many chunks they
    /// take, so their windows are woken before the rest of the cut chunk
    /// is rastered (F-783). `None` once they are taken, or with none.
    cut: Option<usize>,
    /// Entries prewarm queued, for the worker after every first use.
    prewarm: VecDeque<u32>,
    /// The windows that wait on rasters, by wait index (`wait`).
    windows: Vec<WindowWait>,
    /// The id of the raster worker that serves the queues, when one is
    /// attached: a window waits for its first uses only then.
    worker: Option<u64>,
    /// The id the next worker attached gets.
    next_worker: u64,
    /// The worker is asked to return.
    stop: bool,
}

impl AtlasState {
    /// An empty map with room for `reserved` entries and [`ROOM`] more,
    /// over `alloc`, whose RGBA blocks past `rgba_budget` bytes are evicted
    /// first: the room is free from the start.
    fn new(
        alloc: HeapAlloc,
        reserved: usize,
        epochs: Arc<SubmissionEpochs>,
        rgba_budget: u64,
    ) -> Self {
        let cap = reserved + ROOM;
        let mut map = HashMap::default();
        map.reserve(cap);
        Self {
            map,
            entries: Vec::with_capacity(cap),
            resident_bits: BitSet::with_bit_capacity(cap),
            referenced_bits: BitSet::with_bit_capacity(cap),
            pinned_bits: BitSet::with_bit_capacity(cap),
            color_bits: BitSet::with_bit_capacity(cap),
            rgba_budget,
            gpu_visible_bits: BitSet::with_bit_capacity(cap),
            release_submission: Vec::with_capacity(cap),
            free_entries: Vec::new(),
            deferred_frees: Vec::new(),
            deferred_free_bytes: 0,
            epochs,
            current_submission: 0,
            completed_submission: 0,
            atlas_full_entries: 0,
            space_epoch: 0,
            last_atlas_full_epoch: 0,
            clock_word: 0,
            color_clock_word: 0,
            stats: AtlasStats {
                heap_bytes: u64::from(alloc.capacity()),
                rgba_budget,
                ..AtlasStats::default()
            },
            alloc,
            first_use: VecDeque::with_capacity(ROOM),
            backlog: Vec::with_capacity(ROOM),
            turn: 1,
            cut: None,
            prewarm: VecDeque::with_capacity(ROOM),
            windows: Vec::new(),
            worker: None,
            next_worker: 0,
            stop: false,
        }
    }

    /// The counters and gauges.
    pub(crate) const fn stats(&self) -> AtlasStats {
        self.stats
    }

    /// What a slot assigned to entry `id` shows now.
    pub(crate) fn lookup(&self, id: u32) -> Lookup {
        let entry = &self.entries[id as usize];
        match entry.state {
            State::Queued | State::Writing => Lookup::Pending { id },
            State::Unplaced(_) | State::Evicted | State::Free => Lookup::Unplaced,
            State::Resident => Lookup::Resident {
                id,
                location: entry.location,
                size: entry.size,
                bearing: entry.bearing,
                format: entry.format,
            },
        }
    }

    /// Whether entry `id` waits for a writer (queued or being written).
    pub(crate) fn is_pending(&self, id: u32) -> bool {
        matches!(
            self.entries[id as usize].state,
            State::Queued | State::Writing
        )
    }

    /// What a slot of the window at wait index `window` assigned to `key`
    /// shows now. A key with no entry gets one, queued as a first use; a
    /// pending entry counts the window among its waiters, and joins the
    /// first-use queue if it is not there yet. Also whether the entry was
    /// pushed onto the first-use queue (the worker is owed a notify).
    pub(crate) fn request(&mut self, key: GlyphKeyBits, window: u32) -> (Lookup, bool) {
        if self.atlas_full_entries > 0 {
            self.sync_submissions();
        }
        let id = if let Some(&id) = self.map.get(&MapKey(key)) {
            id
        } else {
            if self.map.len() >= self.map.capacity()
                || (self.free_entries.is_empty() && self.entries.len() >= self.entries.capacity())
            {
                self.stats.frame_grows += 1;
            }
            self.stats.first_use += 1;
            self.add(key)
        };
        let lookup = self.lookup(id);
        let mut queued = false;
        match lookup {
            Lookup::Resident { .. } => {
                self.referenced_bits.set(id);
            }
            Lookup::Pending { .. } => {
                self.wait_on(id, window);
                let entry = &mut self.entries[id as usize];
                // Not queued as a first use, or in the backlog: pushed with
                // the newest. A backlog place comes after rows that scrolled
                // in later (a scroll that turns back, another window's page),
                // and the worker skips the copy it reaches second. Only a new
                // first use owes the worker a notify: one with a backlog copy
                // keeps it awake.
                if entry.state == State::Queued && entry.turn != self.turn && entry.turn != TAKEN {
                    queued = entry.turn == NO_TURN;
                    entry.turn = self.turn;
                    entry.queued_copies = entry.queued_copies.saturating_add(1);
                    if self.first_use.len() >= self.first_use.capacity() {
                        self.stats.frame_grows += 1;
                    }
                    self.first_use.push_back(id);
                }
            }
            Lookup::Unplaced => {}
        }
        (lookup, queued)
    }

    /// Queue `key` for the worker behind every first use, unless it has an
    /// entry: whether it was queued.
    fn prewarm(&mut self, key: GlyphKeyBits) -> bool {
        if self.map.contains_key(&MapKey(key)) {
            return false;
        }
        let id = self.add(key);
        self.entries[id as usize].queued_copies = 1;
        self.stats.prewarmed += 1;
        self.prewarm.push_back(id);
        true
    }

    /// A new entry for `key`, queued: its id. Reuses a recycled
    /// [`State::Free`] index when available so long sessions keep the
    /// dense entry table bounded.
    fn add(&mut self, key: GlyphKeyBits) -> u32 {
        let fresh = Entry {
            key,
            state: State::Queued,
            queued_copies: 0,
            location: 0,
            size: [0, 0],
            bearing: [0, 0],
            format: SlotFormat::Coverage,
            refs: 0,
            waiters: 0,
            turn: NO_TURN,
        };
        let id = if let Some(id) = self.free_entries.pop() {
            let idx = id as usize;
            debug_assert_eq!(self.entries[idx].state, State::Free);
            debug_assert!(!self.color_bits.get(id), "an evicted entry left RGBA");
            self.entries[idx] = fresh;
            self.release_submission[idx] = 0;
            self.resident_bits.clear(id);
            self.referenced_bits.clear(id);
            self.pinned_bits.clear(id);
            self.gpu_visible_bits.clear(id);
            id
        } else {
            let id = self.entries.len() as u32;
            self.entries.push(fresh);
            self.release_submission.push(0);
            let len = self.entries.len();
            self.resident_bits.ensure_len(len);
            self.referenced_bits.ensure_len(len);
            self.pinned_bits.ensure_len(len);
            self.gpu_visible_bits.ensure_len(len);
            id
        };
        self.map.insert(MapKey(key), id);
        self.stats.entries += 1;
        self.stats.queued += 1;
        id
    }

    /// A window slot shows or waits for entry `id` from now on.
    pub(crate) fn retain(&mut self, id: u32) {
        let entry = &mut self.entries[id as usize];
        entry.refs += 1;
        if entry.refs == 1 {
            self.stats.referenced += 1;
            self.pinned_bits.set(id);
        }
        self.referenced_bits.set(id);
    }

    /// Mark entry `id` as written into a window's GPU slot table (and
    /// recently referenced for CLOCK).
    pub(crate) fn mark_shown(&mut self, id: u32) {
        self.gpu_visible_bits.set(id);
        self.referenced_bits.set(id);
    }

    /// A window slot that showed or waited for entry `id` no longer does.
    pub(crate) fn release(&mut self, id: u32) {
        let entry = &mut self.entries[id as usize];
        debug_assert!(entry.refs > 0, "a release without a retain");
        if entry.refs == 0 {
            return;
        }
        entry.refs -= 1;
        if entry.refs == 0 {
            let state = entry.state;
            self.stats.referenced -= 1;
            self.pinned_bits.clear(id);
            // Recently unpinned entries keep a second chance in CLOCK and
            // record the latest device submission that may still read their block.
            self.referenced_bits.set(id);
            let submitted = self.epochs.submitted();
            if submitted > self.current_submission {
                self.record_submission(submitted);
            }
            self.release_submission[id as usize] = self.current_submission;
            if state == State::Resident && self.resident_bits.get(id) {
                self.note_space_available();
            } else if state == State::Unplaced(GlyphUnplaced::AtlasFull)
                && self.space_epoch > self.last_atlas_full_epoch
            {
                self.clear_atlas_full_entries();
            }
        }
    }

    /// Entry `id`'s references. For tests.
    #[cfg(test)]
    pub(crate) fn refs(&self, id: u32) -> u32 {
        self.entries[id as usize].refs
    }

    /// Entry `id` is resident: its waiters are told. `has_block` is true
    /// iff it owns a non-empty allocation in [`Self::alloc`].
    fn make_resident(&mut self, id: u32, has_block: bool) {
        let len = self.entries.len();
        let entry = &mut self.entries[id as usize];
        if entry.state == State::Queued {
            self.stats.queued -= 1;
        }
        entry.state = State::Resident;
        if has_block {
            self.resident_bits.set(id);
            if entry.format == SlotFormat::Rgba8 {
                self.color_bits.ensure_len(len);
                self.color_bits.set(id);
                self.stats.color_resident += 1;
                self.stats.color_bytes += u64::from(block_of(entry));
            }
        }
        let waiters = std::mem::take(&mut entry.waiters);
        self.stats.resident += 1;
        self.settle(waiters);
    }

    /// Free the heap block of a `State::Writing` entry whose write never
    /// completed (device loss or panicked writer). No GPU submission has
    /// ever observed its offset, so it can be reclaimed immediately.
    fn free_writing_block(&mut self, id: u32) {
        let entry = self.entries[id as usize];
        if entry.size[0] > 0 && entry.size[1] > 0 {
            self.alloc.free(entry.location);
            self.stats.heap_used = u64::from(self.alloc.used());
            self.note_space_available();
        }
    }

    /// Drain every deferred free whose GPU submission is now complete:
    /// returns the bytes returned to [`Self::alloc`]. Uses `swap_remove` so an
    /// older retired submission behind a newer in-flight submission is never
    /// head-of-line blocked.
    fn drain_deferred(&mut self) -> u64 {
        let mut freed = 0u64;
        let mut i = 0;
        while i < self.deferred_frees.len() {
            if self.deferred_frees[i].submission <= self.completed_submission {
                let item = self.deferred_frees.swap_remove(i);
                let got = u64::from(self.alloc.free(item.offset));
                self.deferred_free_bytes = self
                    .deferred_free_bytes
                    .saturating_sub(u64::from(item.bytes));
                freed += got;
            } else {
                i += 1;
            }
        }
        if freed > 0 {
            self.stats.heap_used = u64::from(self.alloc.used());
            self.note_space_available();
        }
        freed
    }

    /// Whether resident unpinned entry `id`'s heap block can be freed
    /// immediately without colliding with any in-flight GPU submission.
    #[inline]
    fn is_immediately_reclaimable(&self, id: u32) -> bool {
        !self.gpu_visible_bits.get(id)
            || self.release_submission[id as usize] <= self.completed_submission
    }

    /// Evict unpinned resident entry `id`, freeing its heap block right
    /// away or queuing it in [`Self::deferred_frees`] if an in-flight GPU
    /// submission may still read it: returns `(freed_now, deferred_bytes)`.
    fn evict_entry(&mut self, id: u32) -> (u32, u32) {
        let idx = id as usize;
        let entry = self.entries[idx];
        debug_assert_eq!(entry.state, State::Resident);
        debug_assert_eq!(entry.refs, 0);
        debug_assert_eq!(entry.waiters, 0);
        let key = entry.key;
        let location = entry.location;
        debug_assert!(raster_bytes(entry.size, entry.format) > 0);
        let block_bytes = block_of(&entry);
        let release_sub = self.release_submission[idx];
        let defer = self.gpu_visible_bits.get(id) && release_sub > self.completed_submission;

        if self.color_bits.get(id) {
            self.color_bits.clear(id);
            self.stats.color_resident -= 1;
            self.stats.color_bytes -= u64::from(block_bytes);
        }
        self.resident_bits.clear(id);
        self.referenced_bits.clear(id);
        self.gpu_visible_bits.clear(id);
        self.release_submission[idx] = 0;
        self.map.remove(&MapKey(key));
        self.stats.entries -= 1;
        self.stats.resident -= 1;
        self.stats.evicted += 1;

        let slot = &mut self.entries[idx];
        slot.location = 0;
        slot.size = [0, 0];
        slot.bearing = [0, 0];
        slot.format = SlotFormat::Coverage;
        slot.turn = NO_TURN;
        if slot.queued_copies == 0 {
            slot.state = State::Free;
            self.free_entries.push(id);
        } else {
            slot.state = State::Evicted;
        }

        if defer {
            self.deferred_frees.push(DeferredFree {
                offset: location,
                bytes: block_bytes,
                submission: release_sub,
            });
            self.deferred_free_bytes += u64::from(block_bytes);
            (0, block_bytes)
        } else {
            let freed = self.alloc.free(location);
            self.stats.heap_used = u64::from(self.alloc.used());
            self.note_space_available();
            (freed, 0)
        }
    }

    /// On-demand two-pass second-chance CLOCK eviction over dense bitsets
    /// (`resident & !referenced & !pinned` scanned with `trailing_zeros`):
    /// reclaims only until [`HeapAlloc::alloc`] succeeds for `bytes`.
    /// `color` is the new raster's own RGBA block bytes (0 for coverage).
    /// While the RGBA blocks and `color` hold more than the RGBA budget, a
    /// sweep over RGBA entries alone goes first; once they are within it,
    /// or that sweep found no room, a sweep over entries of either format.
    /// Never evicts pinned (`refs > 0`) entries or overwrites blocks whose
    /// GPU submission is still in flight.
    fn evict_for(&mut self, bytes: u32, color: u64) -> Option<u32> {
        if self.over_budget(color)
            && let Some(offset) = self.sweep(bytes, color, true)
        {
            return Some(offset);
        }
        self.sweep(bytes, color, false)
    }

    /// Whether the resident RGBA blocks and `color` more bytes of them hold
    /// more than the RGBA budget.
    #[inline]
    const fn over_budget(&self, color: u64) -> bool {
        self.stats.color_bytes + color > self.rgba_budget
    }

    /// One CLOCK sweep of [`Self::evict_for`]: over RGBA entries only while
    /// they are over the budget (`color_only`, with its own cursor), or
    /// over every entry. The RGBA-only sweep stops at the eviction that
    /// brings them within the budget: it takes no second chance past it,
    /// and its cursor keeps the word it reached.
    fn sweep(&mut self, bytes: u32, color: u64, color_only: bool) -> Option<u32> {
        let words = self.resident_bits.word_count();
        if words == 0 {
            return None;
        }
        let cursor = if color_only {
            self.color_clock_word
        } else {
            self.clock_word
        };
        let start = cursor % words;
        for pass in 0..2 {
            for step in 0..words {
                let w = (start + step) % words;
                let mask = if color_only {
                    self.color_bits.word(w)
                } else {
                    u64::MAX
                };
                let unpinned = self.resident_bits.words[w] & !self.pinned_bits.words[w] & mask;
                if unpinned == 0 {
                    continue;
                }
                let mut cold = unpinned & !self.referenced_bits.words[w];
                while cold != 0 {
                    let bit = cold.trailing_zeros();
                    cold &= cold - 1;
                    let id = (w as u32) * 64 + bit;
                    if !self.is_immediately_reclaimable(id) {
                        continue;
                    }
                    self.evict_entry(id);
                    let next = if cold == 0 { (w + 1) % words } else { w };
                    if let Some(offset) = self.alloc.alloc(bytes) {
                        if color_only {
                            self.color_clock_word = next;
                        } else {
                            self.clock_word = next;
                        }
                        return Some(offset);
                    }
                    // `evict_for` checked the budget before the first
                    // candidate, and only an eviction lowers the RGBA bytes.
                    if color_only && !self.over_budget(color) {
                        self.color_clock_word = next;
                        return None;
                    }
                }
                if pass == 0 {
                    let remaining_unpinned =
                        self.resident_bits.words[w] & !self.pinned_bits.words[w] & mask;
                    self.referenced_bits.words[w] &= !remaining_unpinned;
                }
            }
        }
        None
    }

    /// Note that heap space became available or newly reclaimable, clearing any
    /// transient `AtlasFull` entries so later requests retry cleanly.
    #[inline]
    fn note_space_available(&mut self) {
        self.space_epoch = self.space_epoch.wrapping_add(1);
        if self.atlas_full_entries > 0 {
            self.clear_atlas_full_entries();
        }
    }

    /// Clear `State::Unplaced(GlyphUnplaced::AtlasFull)` entries once space
    /// has been reclaimed or a GPU submission retired, so later requests retry.
    fn clear_atlas_full_entries(&mut self) {
        if self.atlas_full_entries == 0 {
            return;
        }
        for idx in 0..self.entries.len() {
            if self.entries[idx].state == State::Unplaced(GlyphUnplaced::AtlasFull)
                && self.entries[idx].refs == 0
                && self.entries[idx].waiters == 0
            {
                let id = idx as u32;
                let key = self.entries[idx].key;
                self.map.remove(&MapKey(key));
                self.stats.entries -= 1;
                self.atlas_full_entries -= 1;
                let slot = &mut self.entries[idx];
                slot.turn = NO_TURN;
                if slot.queued_copies == 0 {
                    slot.state = State::Free;
                    self.free_entries.push(id);
                } else {
                    slot.state = State::Evicted;
                }
            }
        }
    }

    /// Sync [`Self::current_submission`] and [`Self::completed_submission`]
    /// from the device's shared [`SubmissionEpochs`].
    fn sync_submissions(&mut self) {
        let submitted = self.epochs.submitted();
        if submitted > self.current_submission {
            self.record_submission(submitted);
        }
        let completed = self.epochs.completed();
        if completed > self.completed_submission {
            self.retire_submission(completed);
        }
    }

    /// Whether a non-blocking device poll could plausibly retire an in-flight
    /// GPU submission and unlock heap space (either deferred frees or unpinned
    /// GPU-visible resident blocks while `completed < submitted`).
    fn has_in_flight_blocks(&self) -> bool {
        if self.epochs.completed() >= self.epochs.submitted() {
            return false;
        }
        if !self.deferred_frees.is_empty() {
            return true;
        }
        let words = self.resident_bits.word_count();
        for w in 0..words {
            let unpinned_visible = self.resident_bits.words[w]
                & !self.pinned_bits.words[w]
                & self.gpu_visible_bits.words[w];
            if unpinned_visible != 0 {
                return true;
            }
        }
        false
    }

    /// Explicit on-demand trim (e.g. under memory pressure — never called
    /// periodically or while idle). Drains completed deferred frees, evicts
    /// unpinned unreferenced entries (`include_referenced == false`, clearing
    /// `referenced` on surviving unpinned entries for the next trim) or all
    /// unpinned entries (`include_referenced == true`), and clears previously
    /// `AtlasFull` entries when any bytes were reclaimed.
    #[cfg_attr(not(test), expect(dead_code))]
    pub(crate) fn trim(&mut self, include_referenced: bool) -> TrimReport {
        let mut report = TrimReport {
            freed_bytes: self.drain_deferred(),
            ..TrimReport::default()
        };
        let words = self.resident_bits.word_count();
        for w in 0..words {
            let unpinned = self.resident_bits.words[w] & !self.pinned_bits.words[w];
            if unpinned == 0 {
                continue;
            }
            let mut victims = if include_referenced {
                unpinned
            } else {
                unpinned & !self.referenced_bits.words[w]
            };
            while victims != 0 {
                let bit = victims.trailing_zeros();
                victims &= victims - 1;
                let id = (w as u32) * 64 + bit;
                let (freed, deferred) = self.evict_entry(id);
                report.evicted += 1;
                report.freed_bytes += u64::from(freed);
                report.deferred_bytes += u64::from(deferred);
            }
            if !include_referenced {
                let remaining = self.resident_bits.words[w] & !self.pinned_bits.words[w];
                self.referenced_bits.words[w] &= !remaining;
            }
        }
        if report.freed_bytes > 0 {
            self.clear_atlas_full_entries();
        }
        report
    }

    /// Record that a new GPU submission epoch `submission` was submitted
    /// (blocks released at or before it defer reuse until it completes).
    pub(crate) fn record_submission(&mut self, submission: u64) {
        self.current_submission = self.current_submission.max(submission);
    }

    /// Mark submissions up through `completed` done, drain any deferred frees
    /// tagged with `<= completed`, and clear transient `AtlasFull` entries when
    /// the completed epoch advanced: returns bytes returned to the heap.
    pub(crate) fn retire_submission(&mut self, completed: u64) -> u64 {
        let advanced = completed > self.completed_submission;
        if advanced {
            self.completed_submission = completed;
        }
        let freed = self.drain_deferred();
        if advanced {
            self.note_space_available();
        }
        freed
    }

    /// Entry `id` will never be placed, for `reason` (counted once): its
    /// waiters are told.
    fn unplace(&mut self, id: u32, reason: GlyphUnplaced) {
        let entry = &mut self.entries[id as usize];
        debug_assert!(!matches!(entry.state, State::Unplaced(_)));
        if entry.state == State::Queued {
            self.stats.queued -= 1;
        }
        entry.state = State::Unplaced(reason);
        let waiters = std::mem::take(&mut entry.waiters);
        if reason == GlyphUnplaced::AtlasFull {
            self.atlas_full_entries += 1;
            self.last_atlas_full_epoch = self.space_epoch;
        }
        let count = match reason {
            GlyphUnplaced::AtlasFull => &mut self.stats.atlas_full,
            GlyphUnplaced::TooLarge => &mut self.stats.too_large,
            GlyphUnplaced::Malformed => &mut self.stats.malformed,
            GlyphUnplaced::Lost => &mut self.stats.lost,
            GlyphUnplaced::ColorFailed => &mut self.stats.color_failed,
            GlyphUnplaced::UnknownFace => &mut self.stats.unknown_face,
            GlyphUnplaced::RasterFailed => &mut self.stats.raster_failed,
        };
        *count += 1;
        self.settle(waiters);
    }

    /// `key`'s raster will never be placed, for `reason`: a queued entry is
    /// made unplaced (a key with none gets an unplaced one), and its
    /// waiters are told. A key already written or unplaced is left.
    fn fail(&mut self, key: GlyphKeyBits, reason: GlyphUnplaced) {
        let id = match self.map.get(&MapKey(key)) {
            Some(&id) => id,
            None => self.add(key),
        };
        if self.entries[id as usize].state == State::Queued {
            self.unplace(id, reason);
        }
    }

    /// Take a block for `key`'s raster and mark its entry as being written:
    /// `Ok(None)` when it needs no write (an empty raster, resident at
    /// once) or the key is resident already, `Ok(Some((id, location)))`
    /// for a block to write, `Err` when it cannot be placed (counted once,
    /// its entry made unplaced) or, asked again, was not (the same `Err`).
    /// A queued entry is the one written; a key with none gets one.
    /// `lost`: the device is lost, so a new entry takes no block and is
    /// unplaced ([`GlyphUnplaced::Lost`]), whatever its size. The caller
    /// holds the writer lock, as every writer does from `begin` to
    /// `finish`: an entry still being written was left by a writer that
    /// panicked, and is made unplaced ([`GlyphUnplaced::Lost`]).
    /// One attempt at taking a block for `key`'s raster under the state lock.
    ///
    /// When `allow_poll` is true and heap placement fails (or finds a stale
    /// `AtlasFull` entry) while unpolled in-flight GPU submissions hold
    /// unpinned/deferred blocks, returns [`BeginAttempt::NeedsPoll`] without
    /// modifying the key map so [`GlyphAtlas::fill`] can drop the atlas lock,
    /// run a zero-timeout poll on `DeviceShared`, retire completed epochs, and
    /// retry with `allow_poll = false`.
    fn begin_attempt(
        &mut self,
        key: GlyphKeyBits,
        raster: &GlyphRaster<'_>,
        lost: bool,
        allow_poll: bool,
    ) -> BeginAttempt {
        self.sync_submissions();
        let existing_id = match self.map.get(&MapKey(key)) {
            Some(&id) => match self.entries[id as usize].state {
                State::Unplaced(GlyphUnplaced::AtlasFull)
                    if allow_poll && self.has_in_flight_blocks() =>
                {
                    return BeginAttempt::NeedsPoll;
                }
                State::Unplaced(reason) => return BeginAttempt::Ready(Err(reason)),
                State::Resident => return BeginAttempt::Ready(Ok(None)),
                State::Writing => {
                    self.free_writing_block(id);
                    self.unplace(id, GlyphUnplaced::Lost);
                    return BeginAttempt::Ready(Err(GlyphUnplaced::Lost));
                }
                State::Queued => Some(id),
                State::Evicted | State::Free => unreachable!("evicted entry in map"),
            },
            None => None,
        };
        // Past `u32` it is larger than any heap.
        let bytes = u32::try_from(raster_bytes(raster.size, raster.format)).ok();
        let placed = match bytes {
            _ if lost => Err(GlyphUnplaced::Lost),
            Some(0) => Ok(None),
            Some(bytes) if self.alloc.could_hold(bytes) => {
                // The block an RGBA raster adds to the RGBA bytes.
                let color = match raster.format {
                    SlotFormat::Coverage => 0,
                    SlotFormat::Rgba8 => HeapAlloc::block_bytes(bytes).map_or(0, u64::from),
                };
                let allocated = self.alloc.alloc(bytes).or_else(|| {
                    if self.drain_deferred() > 0
                        && let Some(off) = self.alloc.alloc(bytes)
                    {
                        return Some(off);
                    }
                    self.evict_for(bytes, color)
                });
                if allocated.is_none() && allow_poll && self.has_in_flight_blocks() {
                    return BeginAttempt::NeedsPoll;
                }
                allocated.map(Some).ok_or(GlyphUnplaced::AtlasFull)
            }
            _ => Err(GlyphUnplaced::TooLarge),
        };
        let id = existing_id.unwrap_or_else(|| self.add(key));
        let entry = &mut self.entries[id as usize];
        entry.size = raster.size;
        entry.bearing = raster.bearing;
        entry.format = raster.format;
        let result = match placed {
            Ok(None) => {
                self.make_resident(id, false);
                Ok(None)
            }
            Ok(Some(location)) => {
                entry.state = State::Writing;
                entry.location = location;
                self.stats.queued -= 1;
                self.stats.heap_used = u64::from(self.alloc.used());
                Ok(Some((id, location)))
            }
            Err(reason) => {
                self.unplace(id, reason);
                Err(reason)
            }
        };
        BeginAttempt::Ready(result)
    }

    #[cfg(test)]
    fn begin(
        &mut self,
        key: GlyphKeyBits,
        raster: &GlyphRaster<'_>,
        lost: bool,
    ) -> Result<Option<(u32, u32)>, GlyphUnplaced> {
        match self.begin_attempt(key, raster, lost, false) {
            BeginAttempt::Ready(result) => result,
            BeginAttempt::NeedsPoll => unreachable!("allow_poll is false"),
        }
    }

    /// Entry `id`'s block was written (`written`), or its write failed.
    fn finish(&mut self, id: u32, bytes: u64, written: bool) -> Result<(), GlyphUnplaced> {
        debug_assert_eq!(self.entries[id as usize].state, State::Writing);
        if written {
            self.stats.rasters += 1;
            self.stats.raster_bytes += bytes;
            self.make_resident(id, bytes > 0);
            Ok(())
        } else {
            self.free_writing_block(id);
            self.unplace(id, GlyphUnplaced::Lost);
            Err(GlyphUnplaced::Lost)
        }
    }

    /// Keys for the worker into `out`, each once, skipping entries no
    /// longer queued: up to `most` first uses, or, with none queued, up to
    /// [`PREWARM_CHUNK`] prewarm keys. The first uses that came since the
    /// last chunk go first, then the backlog; those a chunk leaves go to
    /// the backlog's top ([`Self::defer_first_uses`]). A chunk of first
    /// uses is not filled up with prewarm (its windows' wakers come after
    /// the chunk), and a first use queued during a prewarm chunk waits for
    /// a few rasters at most. A first use no slot wants any more (its
    /// slots were reassigned or reset first) goes behind prewarm while
    /// within the fling budget, or is dropped cleanly past it, and no
    /// window waits on it from then on ([`Self::forget`]): the worker
    /// rasters the glyphs windows still wait for first. It looks at
    /// [`SWEEP`] ids at most: true when it stopped there with nothing
    /// taken (the caller takes the lock again to go on, rather than
    /// waiting for work).
    fn next_chunk(&mut self, out: &mut Vec<GlyphKeyBits>, most: usize) -> bool {
        let mut looked = 0;
        let swept = self.next_first_uses(out, most, &mut looked);
        if !out.is_empty() {
            self.defer_first_uses();
            return false;
        }
        if swept {
            // Nothing taken: the first uses stay where they are, and the
            // next take goes on from them.
            return true;
        }
        while out.len() < most.min(PREWARM_CHUNK) {
            if looked == SWEEP {
                return out.is_empty();
            }
            let Some(id) = self.prewarm.pop_front() else {
                break;
            };
            looked += 1;
            let entry = &mut self.entries[id as usize];
            entry.queued_copies = entry.queued_copies.saturating_sub(1);
            if entry.state == State::Evicted {
                if entry.queued_copies == 0 {
                    entry.state = State::Free;
                    self.free_entries.push(id);
                }
                continue;
            }
            if entry.state == State::Queued && !out.contains(&entry.key) {
                out.push(entry.key);
            }
        }
        false
    }

    /// [`Self::next_chunk`]'s first uses, up to `most` into `out`: those
    /// that came since the last chunk first, then the backlog, but not past
    /// a cut's mark ([`Self::cut`]) with any taken. Each id looked at counts
    /// in `looked`; true when it stopped at [`SWEEP`].
    fn next_first_uses(
        &mut self,
        out: &mut Vec<GlyphKeyBits>,
        most: usize,
        looked: &mut usize,
    ) -> bool {
        let swept = self.take_first_uses(out, most, looked);
        // The first uses since a cut are all taken: the next chunk is an
        // ordinary one.
        if let Some(mark) = self.cut
            && self.first_use.is_empty()
            && self.backlog.len() <= mark
        {
            self.cut = None;
        }
        swept
    }

    /// [`Self::next_first_uses`]'s loop.
    fn take_first_uses(
        &mut self,
        out: &mut Vec<GlyphKeyBits>,
        most: usize,
        looked: &mut usize,
    ) -> bool {
        while out.len() < most {
            if *looked == SWEEP {
                return true;
            }
            let id = match self.first_use.pop_front() {
                Some(id) => id,
                None => {
                    if let Some(mark) = self.cut
                        && self.backlog.len() <= mark
                    {
                        // After a cut, the first uses that came since are
                        // chunks of their own; with none of them wanted,
                        // this is an ordinary chunk.
                        if !out.is_empty() {
                            break;
                        }
                        self.cut = None;
                    }
                    match self.backlog.pop() {
                        Some(id) => id,
                        None => break,
                    }
                }
            };
            *looked += 1;
            let entry = &mut self.entries[id as usize];
            entry.queued_copies = entry.queued_copies.saturating_sub(1);
            if entry.state == State::Evicted {
                if entry.queued_copies == 0 {
                    entry.state = State::Free;
                    self.free_entries.push(id);
                }
                continue;
            }
            // The copy reached second: the entry was taken (this chunk or
            // an earlier one), done, or put behind prewarm.
            if entry.state != State::Queued || entry.turn == NO_TURN || entry.turn == TAKEN {
                continue;
            }
            if entry.refs == 0 {
                entry.turn = NO_TURN;
                let waiters = std::mem::take(&mut entry.waiters);
                let key = entry.key;
                self.stats.abandoned += 1;
                let within_budget = self.prewarm.len() < ABANDONED_PREWARM_CAP
                    && self.alloc.used() < self.alloc.capacity() / 2;
                if within_budget {
                    entry.queued_copies = entry.queued_copies.saturating_add(1);
                    self.prewarm.push_back(id);
                } else {
                    if entry.queued_copies == 0 {
                        entry.state = State::Free;
                        self.free_entries.push(id);
                    } else {
                        entry.state = State::Evicted;
                    }
                    self.map.remove(&MapKey(key));
                    self.stats.queued -= 1;
                    self.stats.entries -= 1;
                    self.stats.abandoned_dropped += 1;
                }
                self.forget(waiters);
                continue;
            }
            entry.turn = TAKEN;
            out.push(entry.key);
        }
        false
    }

    /// What a chunk left of the first uses that came since the last one
    /// goes to the backlog's top, to pop in its order: the first uses that
    /// come next go ahead of it in turn, and the first-use queue's turn
    /// moves on. Each id is copied once, and the first-use queue keeps its
    /// capacity, the room a frame pushes into. The backlog grows here when
    /// it must, on the worker's thread.
    fn defer_first_uses(&mut self) {
        if self.first_use.is_empty() {
            return;
        }
        let (front, back) = self.first_use.as_slices();
        self.backlog.extend(back.iter().rev());
        self.backlog.extend(front.iter().rev());
        self.first_use.clear();
        // From 1 to `TAKEN - 1`, around: the sentinels are skipped. After
        // 2^32 - 2 chunks a backlog entry may still hold the new turn:
        // asked for again, it keeps its place.
        self.turn = self.turn % (TAKEN - 1) + 1;
    }

    /// The keys a chunk took and did not raster, `rest` in its order,
    /// handed back by a worker its time budget stopped (F-783): a first
    /// use goes to the backlog's top, to pop in its order behind the first
    /// uses that came since (a chunk of its own, [`Self::cut`]), with a
    /// past turn (a window that asks for it again moves it to the
    /// first-use queue); a prewarm key goes back to prewarm's front. A key
    /// no longer queued is left.
    fn give_back(&mut self, rest: &[GlyphKeyBits]) {
        let past = if self.turn == 1 {
            TAKEN - 1
        } else {
            self.turn - 1
        };
        for &key in rest.iter().rev() {
            let Some(&id) = self.map.get(&MapKey(key)) else {
                continue;
            };
            let entry = &mut self.entries[id as usize];
            if entry.state != State::Queued {
                continue;
            }
            entry.queued_copies = entry.queued_copies.saturating_add(1);
            if entry.turn == TAKEN {
                entry.turn = past;
                self.backlog.push(id);
                self.cut = Some(self.backlog.len());
            } else {
                self.prewarm.push_front(id);
            }
        }
    }

    /// Worker `id` went without a stop: it is detached, and windows stop
    /// waiting for first uses. The first uses it took and did not place go
    /// back on the first-use queue with the backlog (in id order, once
    /// each) for the next worker, and an entry it left being written is
    /// lost: the caller holds the writer lock, so no writer is writing it.
    /// A worker attached since is left as it is.
    fn detach(&mut self, id: u64) {
        if self.worker != Some(id) {
            return;
        }
        self.worker = None;
        self.stop = false;
        self.cut = None;
        self.first_use.clear();
        self.backlog.clear();
        for entry in &mut self.entries {
            entry.queued_copies = 0;
        }
        for &queued_id in &self.prewarm {
            let entry = &mut self.entries[queued_id as usize];
            entry.queued_copies = entry.queued_copies.saturating_add(1);
        }
        for at in 0..self.entries.len() as u32 {
            let entry = self.entries[at as usize];
            match entry.state {
                State::Queued if entry.turn != NO_TURN => {
                    let slot = &mut self.entries[at as usize];
                    slot.turn = self.turn;
                    slot.queued_copies = slot.queued_copies.saturating_add(1);
                    self.first_use.push_back(at);
                }
                State::Writing => {
                    self.free_writing_block(at);
                    self.unplace(at, GlyphUnplaced::Lost);
                }
                State::Evicted if entry.queued_copies == 0 => {
                    self.entries[at as usize].state = State::Free;
                    self.free_entries.push(at);
                }
                _ => {}
            }
        }
        self.wake_waiting();
    }

    /// Restore the room a frame's new keys take ([`ROOM`]): on the
    /// worker's thread, after a chunk. It allocates only when a frame used
    /// the room up. (No frame pushes onto the backlog or the prewarm
    /// queue: they grow on the worker's thread when they must.)
    fn keep_room(&mut self) {
        self.map.reserve(ROOM);
        self.entries.reserve(ROOM);
        self.release_submission.reserve(ROOM);
        let bits = self.entries.capacity();
        self.resident_bits.reserve_bits(bits);
        self.referenced_bits.reserve_bits(bits);
        self.pinned_bits.reserve_bits(bits);
        self.gpu_visible_bits.reserve_bits(bits);
        self.color_bits.reserve_bits(bits);
        self.first_use.reserve(ROOM);
        // Room for abandoned first uses bounded by `ABANDONED_PREWARM_CAP`.
        self.prewarm
            .reserve(self.first_use.capacity().min(ABANDONED_PREWARM_CAP));
    }
}

/// Result of [`AtlasState::begin_attempt`].
enum BeginAttempt {
    Ready(Result<Option<(u32, u32)>, GlyphUnplaced>),
    NeedsPoll,
}

/// The heap's writer: its mapped slab, or the buffer the queue writes.
enum Writer {
    Mapped(MappedSlab),
    Queued(wgpu::Buffer),
}

impl Writer {
    /// The most bytes one open of the mapped heap writes: the snatch lock
    /// it holds for reading is held no longer than a 64 KB copy, which
    /// every present waits out.
    const OPEN_BYTES: usize = 64 << 10;

    /// Write `bytes` at `offset` (a block's, 16-byte aligned): whether all
    /// of them went in. The degraded route pads the tail to a word with
    /// zeros (`scratch`), as `write_buffer` needs.
    fn write(
        &mut self,
        queue: &wgpu::Queue,
        offset: u64,
        bytes: &[u8],
        scratch: &mut Vec<u8>,
    ) -> bool {
        match self {
            Self::Mapped(slab) => {
                let mut at = offset;
                for chunk in bytes.chunks(Self::OPEN_BYTES) {
                    if slab.open(|window| window.write(at, chunk)) != Some(true) {
                        return false;
                    }
                    at += chunk.len() as u64;
                }
                true
            }
            Self::Queued(buffer) => {
                if offset + bytes.len() as u64 > buffer.size() {
                    return false;
                }
                scratch.clear();
                scratch.extend_from_slice(bytes);
                scratch.resize(bytes.len().next_multiple_of(4), 0);
                crate::gpu::write_buffer(queue, buffer, offset, scratch);
                true
            }
        }
    }
}

/// The device's glyph atlas.
pub(crate) struct GlyphAtlas {
    /// The heap, for every window's bind group.
    heap: wgpu::Buffer,
    state: Mutex<AtlasState>,
    /// The worker waits here, with the state lock, for its queues.
    work: Condvar,
    /// The heap's writer and the degraded route's scratch: only a writer
    /// takes it, never a frame thread.
    writer: Mutex<(Writer, Vec<u8>)>,
}

impl std::fmt::Debug for GlyphAtlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphAtlas")
            .field("heap_bytes", &self.heap.size())
            .finish_non_exhaustive()
    }
}

impl GlyphAtlas {
    /// The heap's size in bytes: a raster past it is refused as
    /// [`GlyphUnplaced::TooLarge`] before the worker pads it.
    pub(crate) fn heap_bytes(&self) -> u64 {
        self.heap.size()
    }

    /// A heap of `bytes` (rounded down to 16-byte units, within the
    /// device's storage-binding limit, at least one unit) on `route`, with
    /// `rgba_budget` bytes of RGBA blocks before evictions take them first
    /// (a quarter of the heap when `None`).
    pub(crate) fn new(
        device: &wgpu::Device,
        route: UploadRoute,
        bytes: u64,
        rgba_budget: Option<u64>,
        epochs: Arc<SubmissionEpochs>,
    ) -> Self {
        let limits = device.limits();
        let most = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size)
            .min(u64::from(u32::MAX));
        let unit = u64::from(heap::UNIT);
        let bytes = bytes.clamp(unit, most.max(unit)) & !(unit - 1);
        let mapped = (route == UploadRoute::Mapped)
            .then(|| MappedSlab::new(device, "kui glyph heap", bytes, wgpu::BufferUsages::STORAGE))
            .flatten();
        let writer = mapped.map_or_else(
            || {
                Writer::Queued(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("kui glyph heap"),
                    size: bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }))
            },
            Writer::Mapped,
        );
        let heap = match &writer {
            Writer::Mapped(slab) => slab.buffer().clone(),
            Writer::Queued(buffer) => buffer.clone(),
        };
        let state = AtlasState::new(
            HeapAlloc::new(bytes as u32),
            reserved_entries(bytes),
            epochs,
            rgba_budget.unwrap_or(default_rgba_budget(bytes)),
        );
        let work = Condvar::new();
        // std's condvar on macOS boxes its pthread condvar on first use: a
        // notify here makes that box now, and not in a frame's first
        // notify of the worker.
        work.notify_all();
        Self {
            heap,
            state: Mutex::new(state),
            work,
            writer: Mutex::new((writer, Vec::new())),
        }
    }

    /// The heap's buffer.
    pub(crate) const fn heap(&self) -> &wgpu::Buffer {
        &self.heap
    }

    /// The key map and its lock: take it with [`lock_counted`].
    pub(crate) const fn keys(&self) -> &Mutex<AtlasState> {
        &self.state
    }

    /// The worker's condvar, paired with the key map's lock.
    pub(crate) const fn work(&self) -> &Condvar {
        &self.work
    }

    fn lock(&self, waits: &mut LockWaits) -> MutexGuard<'_, AtlasState> {
        lock_counted(&self.state, waits)
    }

    /// The counters and gauges.
    pub(crate) fn stats(&self) -> AtlasStats {
        self.lock(&mut LockWaits::default()).stats()
    }

    /// Put `raster` in the heap for `key`, unless the key is resident or
    /// unplaced already (then nothing is written: `Ok`, or the entry's
    /// `Err`). A queued entry is the one written; a key with none gets one.
    /// `lost`: the device's loss flag, read under the writer lock (so a
    /// writer that waited for another sees a loss that came meanwhile); on
    /// a lost device nothing is written and the entry is unplaced
    /// ([`GlyphUnplaced::Lost`]), on either route. Under the writer lock,
    /// the block is taken under the state lock, written outside it,
    /// fenced, and marked resident under it again: when this returns `Ok`,
    /// the raster is resident. The windows waiting for it are told; those
    /// owed a waker call get it after the writer's chunk
    /// ([`Self::chunk_done`]).
    pub(crate) fn fill(
        &self,
        shared: &DeviceShared,
        key: GlyphKeyBits,
        raster: &GlyphRaster<'_>,
    ) -> Result<(), GlyphUnplaced> {
        let mut waits = LockWaits::default();
        let bytes = raster_bytes(raster.size, raster.format);
        if raster.pixels.len() as u64 != bytes {
            let mut state = self.lock(&mut waits);
            if state.map.contains_key(&MapKey(key)) {
                state.fail(key, GlyphUnplaced::Malformed);
            } else {
                state.stats.malformed += 1;
            }
            return Err(GlyphUnplaced::Malformed);
        }
        let mut writer = lock_counted(&self.writer, &mut waits);
        let gone = shared.is_lost();
        let attempt = self.lock(&mut waits).begin_attempt(key, raster, gone, true);
        let placed = match attempt {
            BeginAttempt::Ready(result) => result,
            BeginAttempt::NeedsPoll => {
                // Atlas state lock is already dropped before taking the device
                // maintain lock inside `poll_completed_epoch`.
                let completed = shared.poll_completed_epoch();
                let gone = shared.is_lost();
                let mut state = self.lock(&mut waits);
                state.retire_submission(completed);
                match state.begin_attempt(key, raster, gone, false) {
                    BeginAttempt::Ready(result) => result,
                    BeginAttempt::NeedsPoll => unreachable!("allow_poll is false"),
                }
            }
        };
        let Some((id, location)) = placed? else {
            return Ok(());
        };
        let written = !shared.is_lost() && {
            let (writer, scratch) = &mut *writer;
            writer.write(shared.queue(), u64::from(location), raster.pixels, scratch)
        };
        // Every byte of the raster is stored before the entry says it is
        // resident: a frame thread that finds it so (under the lock, taken
        // after this thread's unlock below) names the block in its slot
        // table, and its submission reads the block. On x86-64 this is an
        // `mfence`, which drains the write-combining buffers the mapped
        // heap's stores wait in; the lock's release orders it for the CPU.
        fence(Ordering::SeqCst);
        self.lock(&mut waits).finish(id, bytes, written)
    }

    /// `key`'s raster will never be placed, for `reason`: a queued entry is
    /// made unplaced and its waiters are told.
    pub(crate) fn fail(&self, key: GlyphKeyBits, reason: GlyphUnplaced) {
        self.lock(&mut LockWaits::default()).fail(key, reason);
    }

    /// Queue `keys` for the worker behind every first use (each key with
    /// no entry yet): how many were queued. The room a frame's new keys
    /// take is restored after them, here, off the frame path.
    pub(crate) fn prewarm(&self, keys: impl IntoIterator<Item = GlyphKeyBits>) -> u32 {
        let mut keys = keys.into_iter().peekable();
        let mut queued = 0;
        while keys.peek().is_some() {
            let mut state = self.lock(&mut LockWaits::default());
            let batch = keys
                .by_ref()
                .take(PREWARM_BATCH)
                .filter(|&key| state.prewarm(key))
                .count() as u32;
            state.keep_room();
            drop(state);
            if batch > 0 {
                self.work.notify_one();
            }
            queued += batch;
        }
        queued
    }

    /// Call the waker of every window owed one, outside the lock: a
    /// window that registered for rasters it waits on, one of which is
    /// done since. `scratch` holds the windows between the lock and the
    /// calls. The test fill path's; the worker's is [`Self::chunk_done`].
    #[cfg(feature = "testing")]
    pub(crate) fn wake_owed(&self, scratch: &mut Vec<Arc<GlyphWaiter>>) {
        self.lock(&mut LockWaits::default()).take_owed(scratch);
        call_wakers(scratch);
    }

    /// Attach the device's raster worker: its id, or `None` when one is
    /// attached already. From then on a window waits for its first uses.
    pub(crate) fn attach_worker(&self) -> Option<u64> {
        let mut state = self.lock(&mut LockWaits::default());
        if state.worker.is_some() {
            return None;
        }
        let id = state.next_worker;
        state.next_worker += 1;
        state.worker = Some(id);
        state.stop = false;
        Some(id)
    }

    /// The worker's next keys, up to `most` into `out` (first uses first):
    /// it waits on the queues while they are all empty. False when the worker
    /// is asked to return ([`Self::stop_worker`]); it is detached then.
    pub(crate) fn next_chunk(&self, out: &mut Vec<GlyphKeyBits>, most: usize) -> bool {
        let mut state = self.lock(&mut LockWaits::default());
        loop {
            if state.stop {
                state.stop = false;
                state.worker = None;
                return false;
            }
            let more = state.next_chunk(out, most);
            if !out.is_empty() {
                return true;
            }
            if more {
                // The next sweep, under a take of its own.
                drop(state);
                state = self.lock(&mut LockWaits::default());
                continue;
            }
            state = self
                .work
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// The worker asked its source for `rastered` rasters and placed them
    /// in `ns`, and its time budget left `rest` of the chunk's keys, in
    /// order (none when it ran the chunk out): counted, `rest` handed back
    /// to its queue, the room a frame's new keys take restored, and the
    /// waker of every window owed one called, outside the lock (`scratch`
    /// holds the windows between the two).
    pub(crate) fn chunk_done(
        &self,
        rastered: u64,
        ns: u64,
        rest: &[GlyphKeyBits],
        scratch: &mut Vec<Arc<GlyphWaiter>>,
    ) {
        let mut state = self.lock(&mut LockWaits::default());
        if !rest.is_empty() {
            state.stats.budget_cuts += 1;
            state.give_back(rest);
        }
        state.stats.rastered += rastered;
        state.stats.raster_ns = state.stats.raster_ns.saturating_add(ns);
        state.keep_room();
        state.take_owed(scratch);
        drop(state);
        call_wakers(scratch);
    }

    /// Worker `id` went without a stop (it never ran, or its run
    /// unwound): windows stop waiting for first uses, the first uses it
    /// took and did not place are queued again, and another worker can
    /// attach. A worker attached since is left as it is.
    pub(crate) fn detach_worker(&self, id: u64) {
        let mut waits = LockWaits::default();
        let _writer = lock_counted(&self.writer, &mut waits);
        self.lock(&mut waits).detach(id);
    }

    /// Ask worker `id` to return once its chunk is done: from now on no
    /// window waits for first uses, and those waiting stop. A worker
    /// attached since is left as it is.
    pub(crate) fn stop_worker(&self, id: u64) {
        let mut state = self.lock(&mut LockWaits::default());
        if state.worker == Some(id) {
            state.stop = true;
            state.wake_waiting();
        }
        drop(state);
        self.work.notify_all();
    }

    /// How many windows are inside their first-use wait. For tests.
    #[cfg(feature = "testing")]
    pub(crate) fn windows_waiting(&self) -> usize {
        self.lock(&mut LockWaits::default()).windows_waiting()
    }

    /// The worker's thread did not get its QoS class.
    pub(crate) fn count_qos_failure(&self) {
        self.lock(&mut LockWaits::default()).stats.qos_failures += 1;
    }
}

/// Call each waker in `waiters`, emptying it: outside every lock.
fn call_wakers(waiters: &mut Vec<Arc<GlyphWaiter>>) {
    for waiter in waiters.drain(..) {
        waiter.wake();
    }
}

#[cfg(test)]
mod tests {
    use std::hash::BuildHasher;

    use super::*;

    fn key(words: [u32; 4]) -> GlyphKeyBits {
        GlyphKeyBits::from_words(words)
    }

    pub(super) fn state(bytes: u32) -> AtlasState {
        budgeted(bytes, default_rgba_budget(u64::from(bytes)))
    }

    /// A state over a heap of `bytes` with an RGBA budget of `budget`.
    fn budgeted(bytes: u32, budget: u64) -> AtlasState {
        AtlasState::new(
            HeapAlloc::new(bytes),
            0,
            Arc::new(SubmissionEpochs::default()),
            budget,
        )
    }

    /// `key` requested by a slot of the window at `window`, which keeps
    /// it while pending (as a slot table does).
    fn want(state: &mut AtlasState, key: GlyphKeyBits, window: u32) -> (Lookup, bool) {
        let (lookup, queued) = state.request(key, window);
        if let Lookup::Pending { id } = lookup {
            state.retain(id);
        }
        (lookup, queued)
    }

    /// What a slot assigned to `key` would show, without asking for it:
    /// `None` for a key with no entry.
    pub(super) fn look(state: &AtlasState, key: GlyphKeyBits) -> Option<Lookup> {
        state.map.get(&MapKey(key)).map(|&id| state.lookup(id))
    }

    fn raster(size: [u16; 2]) -> GlyphRaster<'static> {
        GlyphRaster {
            size,
            bearing: [1, -9],
            format: SlotFormat::Coverage,
            pixels: &[],
        }
    }

    /// An RGBA raster of `size` (its texels unread by `begin`).
    fn rgba(size: [u16; 2]) -> GlyphRaster<'static> {
        GlyphRaster {
            format: SlotFormat::Rgba8,
            ..raster(size)
        }
    }

    #[test]
    fn every_word_of_a_key_moves_its_hash() {
        let hasher = BuildHasherDefault::<KeyHasher>::default();
        let base = hasher.hash_one(MapKey(key([1, 2, 3, 4])));
        for word in 0..4 {
            let mut words = [1, 2, 3, 4];
            words[word] ^= 1 << 7;
            assert_ne!(hasher.hash_one(MapKey(key(words))), base, "word {word}");
        }
    }

    #[test]
    fn a_placed_key_is_pending_until_written_then_resident() {
        let mut state = state(64);
        let a = key([1, 0, 0, 0]);
        assert_eq!(look(&state, a), None, "no entry yet");
        let (id, location) = state
            .begin(a, &raster([4, 4]), false)
            .expect("room")
            .expect("a block to write");
        assert_eq!(location, 0);
        assert_eq!(
            look(&state, a),
            Some(Lookup::Pending { id }),
            "being written"
        );
        assert_eq!(state.stats.queued, 0, "being written is not queued");
        state.finish(id, 16, true).expect("written");
        assert_eq!(
            state.begin(a, &raster([4, 4]), false),
            Ok(None),
            "known: no write"
        );
        assert_eq!(
            look(&state, a),
            Some(Lookup::Resident {
                id,
                location: 0,
                size: [4, 4],
                bearing: [1, -9],
                format: SlotFormat::Coverage,
            })
        );
        let counted = state.stats;
        assert_eq!(
            (
                counted.entries,
                counted.resident,
                counted.rasters,
                counted.raster_bytes
            ),
            (1, 1, 1, 16)
        );
        assert_eq!(counted.heap_used, 16);
    }

    #[test]
    fn a_glyph_that_cannot_be_placed_is_counted_once_and_stays_unplaced() {
        let mut state = state(32);
        let big = key([1, 0, 0, 0]);
        assert_eq!(
            state.begin(big, &raster([8, 8]), false),
            Err(GlyphUnplaced::TooLarge)
        );
        let fits = key([2, 0, 0, 0]);
        assert!(
            state
                .begin(fits, &raster([4, 6]), false)
                .expect("room")
                .is_some()
        );
        let late = key([3, 0, 0, 0]);
        assert_eq!(
            state.begin(late, &raster([4, 4]), false),
            Err(GlyphUnplaced::AtlasFull),
            "8 bytes left for a 16-byte block"
        );
        assert_eq!(look(&state, big), Some(Lookup::Unplaced));
        assert_eq!(look(&state, late), Some(Lookup::Unplaced));
        // Asking again changes nothing and counts nothing: each key
        // answers its own reason.
        assert_eq!(
            state.begin(late, &raster([4, 4]), false),
            Err(GlyphUnplaced::AtlasFull)
        );
        assert_eq!(
            state.begin(big, &raster([8, 8]), false),
            Err(GlyphUnplaced::TooLarge)
        );
        assert_eq!(
            (state.stats.too_large, state.stats.atlas_full),
            (1, 1),
            "each counted once"
        );
        let space = key([4, 0, 0, 0]);
        assert_eq!(state.begin(space, &raster([0, 12]), false), Ok(None));
        assert!(
            matches!(
                look(&state, space),
                Some(Lookup::Resident { size: [0, 12], .. })
            ),
            "an empty raster is resident at once and takes no block"
        );
        assert_eq!(state.stats.heap_used, 32);
    }

    #[test]
    fn references_count_the_slots_that_show_an_entry() {
        let mut state = state(64);
        let a = key([5, 0, 0, 0]);
        let (id, _) = state.begin(a, &raster([2, 2]), false).unwrap().unwrap();
        state.finish(id, 4, true).unwrap();
        state.retain(id);
        state.retain(id);
        assert_eq!((state.refs(id), state.stats.referenced), (2, 1));
        state.release(id);
        state.release(id);
        assert_eq!((state.refs(id), state.stats.referenced), (0, 0));
        let failed = key([6, 0, 0, 0]);
        let (id, _) = state
            .begin(failed, &raster([2, 2]), false)
            .unwrap()
            .unwrap();
        assert_eq!(state.finish(id, 4, false), Err(GlyphUnplaced::Lost));
        assert_eq!(look(&state, failed), Some(Lookup::Unplaced));
        assert_eq!(
            state.begin(failed, &raster([2, 2]), false),
            Err(GlyphUnplaced::Lost),
            "asked again, the same reason"
        );
    }

    #[test]
    fn an_entry_a_writer_left_half_written_is_lost() {
        let mut state = state(64);
        let a = key([9, 0, 0, 0]);
        assert!(state.begin(a, &raster([2, 2]), false).unwrap().is_some());
        // No finish: the writer panicked. The next writer of the key, under
        // the writer lock, finds it still being written.
        assert_eq!(
            state.begin(a, &raster([2, 2]), false),
            Err(GlyphUnplaced::Lost)
        );
        assert_eq!(look(&state, a), Some(Lookup::Unplaced));
        assert_eq!(
            state.begin(a, &raster([2, 2]), false),
            Err(GlyphUnplaced::Lost)
        );
        assert_eq!(state.stats.lost, 1, "counted once");
    }

    #[test]
    fn on_a_lost_device_a_new_key_takes_no_block_whatever_its_size() {
        let mut state = state(64);
        let resident = key([10, 0, 0, 0]);
        let (id, _) = state
            .begin(resident, &raster([4, 4]), false)
            .unwrap()
            .unwrap();
        state.finish(id, 16, true).unwrap();
        assert_eq!(
            state.begin(resident, &raster([4, 4]), true),
            Ok(None),
            "known"
        );
        for (n, size) in [[4, 4], [0, 12], [9, 9], [6, 6]].into_iter().enumerate() {
            let fresh = key([11 + n as u32, 0, 0, 0]);
            assert_eq!(
                state.begin(fresh, &raster(size), true),
                Err(GlyphUnplaced::Lost),
                "{size:?}"
            );
            assert_eq!(look(&state, fresh), Some(Lookup::Unplaced));
        }
        let counted = state.stats;
        assert_eq!(
            (
                counted.lost,
                counted.too_large,
                counted.atlas_full,
                counted.heap_used
            ),
            (4, 0, 0, 16)
        );
    }

    #[test]
    fn the_map_is_reserved_from_the_heap() {
        assert_eq!(reserved_entries(4 << 20), ROOM);
        assert_eq!(reserved_entries(8 << 20), 16_384);
        assert_eq!(reserved_entries(64 << 10), ROOM, "at least the room");
        assert_eq!(reserved_entries(1 << 30), 65_536, "at most 65,536");
    }

    #[test]
    fn the_room_is_free_from_the_start_and_restored_after_a_chunk() {
        let mut state = state(1024);
        let mut n = 0;
        let mut request = |state: &mut AtlasState| {
            n += 1;
            state.request(key([n, 0, 0, 0]), 0);
        };
        for _ in 0..ROOM {
            request(&mut state);
        }
        assert_eq!(state.stats.frame_grows, 0, "the room, made with the map");
        // Past the room a frame grows the tables, counted.
        for _ in 0..4 * ROOM {
            if state.stats.frame_grows > 0 {
                break;
            }
            request(&mut state);
        }
        assert!(state.stats.frame_grows > 0);
        state.keep_room();
        let grows = state.stats.frame_grows;
        for _ in 0..ROOM {
            request(&mut state);
        }
        assert_eq!(state.stats.frame_grows, grows, "the room, restored");
    }

    #[test]
    fn a_first_use_queues_its_key_once_ahead_of_prewarm() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [a, b, c] = [20, 21, 22].map(|n| key([n, 0, 0, 0]));
        assert!(state.prewarm(a) && state.prewarm(b));
        assert!(!state.prewarm(a), "a key with an entry is not queued again");
        let (lookup, queued) = want(&mut state, c, window);
        assert!(matches!(lookup, Lookup::Pending { .. }) && queued);
        let (_, again) = want(&mut state, c, window);
        assert!(!again, "queued once");
        // A prewarmed key a window waits on joins the first-use queue.
        let (_, promoted) = want(&mut state, b, window);
        assert!(promoted);
        assert_eq!(
            (
                state.stats.first_use,
                state.stats.prewarmed,
                state.stats.queued
            ),
            (1, 2, 3)
        );
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 2);
        assert_eq!(chunk, [c, b], "first uses first");
        chunk.clear();
        state.next_chunk(&mut chunk, 8);
        assert_eq!(chunk, [a, b], "then prewarm, still queued");
        // An entry written meanwhile is skipped.
        let (id, _) = state.begin(a, &raster([2, 2]), false).unwrap().unwrap();
        state.finish(id, 4, true).unwrap();
        assert!(state.prewarm.is_empty() && state.first_use.is_empty());
        state.prewarm.push_back(id);
        chunk.clear();
        state.next_chunk(&mut chunk, 8);
        assert!(chunk.is_empty(), "no longer queued");
    }

    #[test]
    fn a_chunk_of_first_uses_takes_no_prewarm_and_prewarm_comes_a_few_keys_a_time() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let warm: Vec<_> = (0..6).map(|n| key([40 + n, 0, 0, 0])).collect();
        for &key in &warm {
            assert!(state.prewarm(key));
        }
        let first = key([50, 0, 0, 0]);
        want(&mut state, first, window);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [first], "the first use alone: its waker comes first");
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, warm[..PREWARM_CHUNK]);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, warm[PREWARM_CHUNK..]);
    }

    #[test]
    fn a_terminal_failure_unplaces_a_queued_key_and_counts_its_reason() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        for (n, reason) in [
            GlyphUnplaced::ColorFailed,
            GlyphUnplaced::UnknownFace,
            GlyphUnplaced::RasterFailed,
            GlyphUnplaced::Malformed,
        ]
        .into_iter()
        .enumerate()
        {
            let k = key([30 + n as u32, 0, 0, 0]);
            state.request(k, window);
            state.fail(k, reason);
            assert_eq!(look(&state, k), Some(Lookup::Unplaced), "{reason}");
            state.fail(k, GlyphUnplaced::Lost);
        }
        let counted = state.stats;
        assert_eq!(
            (
                counted.color_failed,
                counted.unknown_face,
                counted.raster_failed,
                counted.malformed,
                counted.lost,
                counted.queued
            ),
            (1, 1, 1, 1, 0, 0),
            "each once; a second failure changes nothing"
        );
        assert_eq!(state.windows[window as usize].outstanding, 0);
    }

    #[test]
    fn a_worker_gone_without_a_stop_leaves_its_taken_first_uses_to_the_next() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        state.worker = Some(0);
        let keys = [40, 41, 42].map(|n| key([n, 0, 0, 0]));
        for k in keys {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, keys);
        // It took all three, began writing the first, and unwound.
        assert!(
            state
                .begin(keys[0], &raster([2, 2]), false)
                .unwrap()
                .is_some()
        );
        state.detach(1);
        assert_eq!(
            state.worker,
            Some(0),
            "another worker's id detaches nothing"
        );
        state.detach(0);
        assert_eq!(state.worker, None);
        assert_eq!(look(&state, keys[0]), Some(Lookup::Unplaced));
        assert_eq!(state.stats.lost, 1);
        assert_eq!(state.windows[window as usize].outstanding, 2);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, keys[1..], "the next worker rasters the rest");
    }

    #[test]
    fn a_first_use_no_slot_wants_goes_behind_prewarm_and_no_window_waits_on_it() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [gone, wanted, warm] = [50, 51, 52].map(|n| key([n, 0, 0, 0]));
        // `gone`'s slot was reassigned before the worker reached it.
        state.request(gone, window);
        let (Lookup::Pending { id }, _) = state.request(wanted, window) else {
            panic!("a first use");
        };
        state.retain(id);
        state.prewarm(warm);
        state.set_waiting(window, true);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [wanted], "the wanted first use alone");
        assert_eq!(state.stats.abandoned, 1);
        assert_eq!(state.windows[window as usize].outstanding, 1);
        assert!(state.is_waiting(window), "it still waits on `wanted`");
        // Asked for again, it is a first use again, ahead of prewarm.
        let (Lookup::Pending { id }, queued) = state.request(gone, window) else {
            panic!("still queued");
        };
        state.retain(id);
        assert!(queued);
        assert_eq!(state.windows[window as usize].outstanding, 2);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [gone]);
    }

    #[test]
    fn a_sweep_looks_at_a_bounded_number_of_ids_under_one_lock_take() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        // More first uses than one sweep looks at, none wanted any more,
        // then one wanted.
        let gone = SWEEP as u32 + 10;
        for n in 0..gone {
            state.request(key([70, n, 0, 0]), window);
        }
        let wanted = key([71, 0, 0, 0]);
        want(&mut state, wanted, window);
        let mut chunk = Vec::new();
        assert!(
            state.next_chunk(&mut chunk, crate::RASTER_CHUNK),
            "more to look at"
        );
        assert!(chunk.is_empty());
        assert_eq!(state.stats.abandoned, SWEEP as u64);
        assert!(!state.next_chunk(&mut chunk, crate::RASTER_CHUNK));
        assert_eq!(chunk, [wanted]);
        assert_eq!(state.stats.abandoned, u64::from(gone));
        // Then prewarm: the abandoned, still queued.
        chunk.clear();
        assert!(!state.next_chunk(&mut chunk, crate::RASTER_CHUNK));
        assert_eq!(chunk.len(), PREWARM_CHUNK);
    }

    #[test]
    fn a_first_use_another_window_still_wants_is_not_abandoned() {
        let mut state = state(1024);
        let [a, b] = [(); 2].map(|()| state.join(Arc::new(GlyphWaiter::new())));
        let shared = key([80, 0, 0, 0]);
        let (Lookup::Pending { id }, _) = want(&mut state, shared, a) else {
            panic!("a first use");
        };
        want(&mut state, shared, b);
        // `a`'s slot is reassigned; `b`'s still wants the key.
        state.release(id);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [shared]);
        assert_eq!(state.stats.abandoned, 0);
    }

    #[test]
    fn a_window_at_the_shared_bit_counts_nothing_and_waits_on_for_a_landing() {
        let mut state = state(1024);
        let windows: Vec<u32> = (0..=wait::SHARED)
            .map(|_| state.join(Arc::new(GlyphWaiter::new())))
            .collect();
        let last = windows[wait::SHARED];
        let gone = key([81, 0, 0, 0]);
        state.request(gone, last);
        state.set_waiting(last, true);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [gone], "behind prewarm, which has nothing else");
        assert_eq!(state.stats.abandoned, 1);
        assert_eq!(state.windows[last as usize].outstanding, 0);
        assert!(state.is_waiting(last), "any landing wakes it");
    }

    #[test]
    fn a_window_waiting_only_on_first_uses_no_slot_wants_is_woken() {
        let mut state = state(1024);
        let waiter = Arc::new(GlyphWaiter::new());
        let window = state.join(Arc::clone(&waiter));
        let gone = key([60, 0, 0, 0]);
        state.request(gone, window);
        state.set_waiting(window, true);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [gone], "with nothing else queued, prewarm takes it");
        assert!(!state.is_waiting(window), "woken");
        assert_eq!(state.windows[window as usize].outstanding, 0);
        assert!(!waiter.landed(), "nothing landed");
    }

    /// Entry `key`'s id.
    fn id(state: &AtlasState, key: GlyphKeyBits) -> u32 {
        state.map[&MapKey(key)]
    }

    #[test]
    fn first_uses_that_come_after_a_backlog_go_ahead_of_it_each_chunk_in_order() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        // Three frames' first uses: `a*`, then `b*`, then `c0`.
        let [a0, a1, a2, a3, b0, b1, b2, b3, c0, p] =
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9].map(|n| key([90, n, 0, 0]));
        // The first frame asks for four; the worker's chunk holds one.
        for k in [a0, a1, a2, a3] {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 1);
        assert_eq!(chunk, [a0]);
        // The next frame asks for four, and `a2`'s slot is reassigned.
        for k in [b0, b1, b2, b3] {
            want(&mut state, k, window);
        }
        state.release(id(&state, a2));
        chunk.clear();
        state.next_chunk(&mut chunk, 2);
        assert_eq!(chunk, [b0, b1], "the newest first uses first, in order");
        // A third frame asks for `c0`; prewarm queues `p`.
        want(&mut state, c0, window);
        assert!(state.prewarm(p));
        chunk.clear();
        state.next_chunk(&mut chunk, 8);
        assert_eq!(
            chunk,
            [c0, b2, b3, a1, a3],
            "then what each chunk before left, the latest first, each in \
             order; `a2` goes behind prewarm, and no prewarm joins the chunk"
        );
        assert_eq!(state.stats.abandoned, 1);
        assert_eq!(
            state.windows[window as usize].outstanding, 8,
            "nine waited on, none done, `a2` no longer"
        );
        assert_eq!(state.prewarm, [id(&state, p), id(&state, a2)]);
        assert!(state.first_use.is_empty() && state.backlog.is_empty());
    }

    #[test]
    fn a_chunk_defers_what_it_leaves_onto_the_backlog_to_pop_in_order() {
        let mut state = state(1024);
        let turn = state.turn;
        state.defer_first_uses();
        assert_eq!(state.turn, turn, "nothing left: the turn stays");
        state.backlog.push(9);
        // A first-use queue that wraps: its ids are in two slices.
        state.first_use = VecDeque::with_capacity(4);
        state.first_use.extend([0, 0, 1]);
        state.first_use.drain(..2);
        state.first_use.extend([2, 3, 4]);
        assert!(!state.first_use.as_slices().1.is_empty(), "it wraps");
        state.defer_first_uses();
        state.first_use.push_back(5);
        state.defer_first_uses();
        assert!(state.first_use.is_empty());
        assert_eq!(state.turn, turn + 2);
        let popped: Vec<u32> = std::iter::from_fn(|| state.backlog.pop()).collect();
        assert_eq!(popped, [5, 1, 2, 3, 4, 9]);
    }

    /// The keys a chunk did not reach, handed back (F-783), pop after the
    /// first uses that came since, in their order, each queued once; one a
    /// window asks for again moves to the first-use queue, and its backlog
    /// copy is skipped.
    #[test]
    fn a_cut_chunk_s_rest_goes_behind_the_first_uses_that_came_since() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [s0, s1, s2, s3, n0, n1] = [0, 1, 2, 3, 4, 5].map(|n| key([96, n, 0, 0]));
        for k in [s0, s1, s2, s3] {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [s0, s1, s2, s3]);
        // The worker rastered `s0` and its budget ran out.
        state.give_back(&chunk[1..]);
        assert_eq!(
            [s1, s2, s3].map(|k| state.entries[id(&state, k) as usize].queued_copies),
            [1, 1, 1],
            "each queued once"
        );
        // Meanwhile a frame asks for `n0` and `n1`, and again for `s2`.
        want(&mut state, n0, window);
        want(&mut state, n1, window);
        want(&mut state, s2, window);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(
            chunk,
            [n0, n1, s2],
            "the first uses since, `s2` with them, a chunk of their own"
        );
        assert_eq!(
            state.entries[id(&state, s2) as usize].queued_copies,
            1,
            "its given-back copy, still on the backlog"
        );
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [s1, s3], "then the rest, in order");
        assert_eq!(state.entries[id(&state, s2) as usize].queued_copies, 0);
        assert!(state.first_use.is_empty() && state.backlog.is_empty());
    }

    /// More first uses since a cut than a chunk takes are chunks of their
    /// own until all are taken, the rest of the cut chunk after them.
    #[test]
    fn first_uses_since_a_cut_past_a_chunk_stay_ahead_of_its_rest() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [s0, s1, s2, n0, n1, n2] = [0, 1, 2, 3, 4, 5].map(|n| key([101, n, 0, 0]));
        for k in [s0, s1, s2] {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        state.give_back(&chunk[1..]);
        for k in [n0, n1, n2] {
            want(&mut state, k, window);
        }
        chunk.clear();
        state.next_chunk(&mut chunk, 2);
        assert_eq!(chunk, [n0, n1], "a full chunk of first uses since");
        assert!(state.cut.is_some(), "one of them is left");
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [n2], "the last of them, alone");
        assert_eq!(state.cut, None);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [s1, s2], "then the cut chunk's rest");
    }

    /// With no first use since a cut, the next chunk takes the rest.
    #[test]
    fn a_cut_chunk_s_rest_is_the_next_chunk_when_nothing_came_since() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let keys = [0, 1, 2].map(|n| key([98, n, 0, 0]));
        for k in keys {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        state.give_back(&chunk[1..]);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, keys[1..]);
        assert_eq!(state.cut, None, "taken: the next chunk is an ordinary one");
    }

    /// A given-back first use whose slots were all reassigned since is
    /// abandoned when the worker reaches it, and its window forgets it.
    #[test]
    fn a_given_back_first_use_no_slot_wants_is_abandoned() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [s0, s1] = [0, 1].map(|n| key([99, n, 0, 0]));
        for k in [s0, s1] {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        state.give_back(&chunk[1..]);
        state.release(id(&state, s1));
        let outstanding = state.windows[window as usize].outstanding;
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [s1], "behind prewarm, which has nothing else");
        assert_eq!(state.stats.abandoned, 1);
        assert_eq!(
            state.windows[window as usize].outstanding,
            outstanding - 1,
            "forgotten"
        );
        assert_eq!(state.entries[id(&state, s1) as usize].queued_copies, 0);
    }

    /// A worker gone after a cut leaves the next one every key it took
    /// and did not place, once each, the given-back ones with them.
    #[test]
    fn a_worker_gone_after_a_cut_leaves_its_rest_to_the_next_once() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        state.worker = Some(0);
        let keys = [0, 1, 2, 3].map(|n| key([100, n, 0, 0]));
        for k in keys {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        state.give_back(&chunk[2..]);
        state.detach(0);
        assert_eq!(state.cut, None);
        assert_eq!(
            (state.first_use.len(), state.backlog.len()),
            (4, 0),
            "every first use once, on the first-use queue"
        );
        assert!(
            keys.iter()
                .all(|k| state.entries[id(&state, *k) as usize].queued_copies == 1)
        );
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, keys, "in id order");
    }

    /// A prewarm chunk's rest goes back to prewarm's front, in order, and
    /// a key no longer queued is left.
    #[test]
    fn a_cut_prewarm_chunk_s_rest_goes_back_to_prewarm_s_front() {
        let mut state = state(1 << 20);
        let [p0, p1, p2, p3, p4] = [0, 1, 2, 3, 4].map(|n| key([97, n, 0, 0]));
        for k in [p0, p1, p2, p3, p4] {
            assert!(state.prewarm(k));
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [p0, p1, p2, p3]);
        state.fail(p2, GlyphUnplaced::ColorFailed);
        state.give_back(&chunk[1..]);
        assert_eq!(
            state.prewarm,
            [p1, p3, p4].map(|k| id(&state, k)),
            "`p2` failed meanwhile: left"
        );
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(chunk, [p1, p3, p4]);
    }

    #[test]
    fn a_take_that_only_sweeps_leaves_the_first_uses_where_they_are() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [taken, old, x, y, z] = [0, 1, 2, 3, 4].map(|n| key([94, n, 0, 0]));
        want(&mut state, taken, window);
        want(&mut state, old, window);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 1);
        assert_eq!(chunk, [taken]);
        let turn = state.turn;
        // More first uses no slot wants than a sweep looks at, then two
        // wanted.
        for n in 0..SWEEP as u32 {
            state.request(key([95, n, 0, 0]), window);
        }
        want(&mut state, x, window);
        want(&mut state, y, window);
        chunk.clear();
        assert!(state.next_chunk(&mut chunk, crate::RASTER_CHUNK));
        assert!(chunk.is_empty());
        assert_eq!(
            (state.first_use.len(), state.backlog.len(), state.turn),
            (2, 1, turn),
            "nothing moved to the backlog"
        );
        // A frame asks for `z` before the worker takes again.
        want(&mut state, z, window);
        assert!(!state.next_chunk(&mut chunk, crate::RASTER_CHUNK));
        assert_eq!(chunk, [x, y, z, old]);
    }

    #[test]
    fn one_take_looks_at_a_sweep_across_the_first_uses_the_backlog_and_prewarm() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        // A chunk leaves 154 first uses to the backlog; their slots go.
        for n in 0..155 {
            want(&mut state, key([98, n, 0, 0]), window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 1);
        for n in 1..155 {
            state.release(id(&state, key([98, n, 0, 0])));
        }
        // 100 first uses no slot wants, and prewarm.
        for n in 0..100 {
            state.request(key([99, n, 0, 0]), window);
        }
        let warm = [0, 1, 2].map(|n| key([100, n, 0, 0]));
        for k in warm {
            state.prewarm(k);
        }
        // 254 looked at and put behind prewarm, then two prewarm keys.
        chunk.clear();
        assert!(!state.next_chunk(&mut chunk, crate::RASTER_CHUNK));
        assert_eq!(chunk, warm[..2]);
        assert_eq!(state.stats.abandoned, 254);
        assert_eq!(state.prewarm.len(), 1 + 254);
    }

    #[test]
    fn a_key_in_the_backlog_asked_for_again_goes_to_the_newest_first_uses() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let other = state.join(Arc::new(GlyphWaiter::new()));
        let [a0, a1, a2, b0, b1] = [0, 1, 2, 3, 4].map(|n| key([96, n, 0, 0]));
        for k in [a0, a1, a2] {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 1);
        assert_eq!(chunk, [a0]);
        for k in [b0, b1] {
            want(&mut state, k, window);
        }
        chunk.clear();
        state.next_chunk(&mut chunk, 1);
        assert_eq!(chunk, [b0]);
        // The scroll turns back: a slot asks for `a2` again; another
        // window asks for `a1`. Both are in the backlog, which keeps the
        // worker awake: no notify is owed.
        assert!(!want(&mut state, a2, window).1);
        assert!(!want(&mut state, a1, other).1);
        assert_eq!(state.first_use.len(), 2, "each pushed with the newest");
        want(&mut state, a2, window);
        assert_eq!(state.first_use.len(), 2, "once a turn");
        chunk.clear();
        state.next_chunk(&mut chunk, 8);
        assert_eq!(chunk, [a2, a1, b1], "their backlog copies are skipped");
        assert_eq!(state.stats.abandoned, 0);
        assert!(state.backlog.is_empty());
    }

    #[test]
    fn a_slot_reassigned_the_same_pending_key_queues_it_once() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let k = key([93, 0, 0, 0]);
        // A slot table releases a slot's old entry before it asks for the
        // new key, so the entry has no slot between the two.
        let (lookup, queued) = want(&mut state, k, window);
        assert!(queued);
        let Lookup::Pending { id } = lookup else {
            panic!("{lookup:?}")
        };
        state.release(id);
        assert!(!want(&mut state, k, window).1);
        assert_eq!(state.first_use, [id], "queued once");
    }

    #[test]
    fn a_copy_left_behind_is_skipped_once_its_entry_went_behind_prewarm() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let [a0, a1] = [0, 1].map(|n| key([97, n, 0, 0]));
        want(&mut state, a0, window);
        want(&mut state, a1, window);
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 1);
        assert_eq!(chunk, [a0]);
        // `a1`, in the backlog, is let go, asked for again (a second copy),
        // and let go again before the worker reaches either copy.
        let a1_id = id(&state, a1);
        state.release(a1_id);
        want(&mut state, a1, window);
        state.release(a1_id);
        chunk.clear();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert_eq!(state.stats.abandoned, 1, "put behind prewarm once");
        assert_eq!(chunk, [a1], "then taken as prewarm");
        assert!(state.prewarm.is_empty() && state.backlog.is_empty());
    }

    #[test]
    fn a_worker_gone_without_a_stop_leaves_its_backlog_to_the_next_once() {
        let mut state = state(1024);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        state.worker = Some(0);
        let keys = [43, 44, 45].map(|n| key([n, 0, 0, 0]));
        for k in keys {
            want(&mut state, k, window);
        }
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, 1);
        assert_eq!(chunk, [keys[0]]);
        // `keys[2]` asked for again: a second copy.
        want(&mut state, keys[2], window);
        assert_eq!((state.first_use.len(), state.backlog.len()), (1, 2));
        state.detach(0);
        assert_eq!(
            (state.first_use.len(), state.backlog.len()),
            (3, 0),
            "every first use once, on the first-use queue"
        );
        // The next worker: every first use once, in id order (the first
        // was taken, not placed).
        let mut taken = Vec::new();
        for _ in 0..8 {
            chunk.clear();
            state.next_chunk(&mut chunk, 1);
            taken.extend_from_slice(&chunk);
        }
        assert_eq!(taken, keys);
    }

    #[test]
    fn a_chunk_keeps_the_room_a_frame_pushes_its_first_uses_into() {
        let mut state = state(1 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));
        let half = ROOM as u32 / 2;
        // A frame asks for half the room; the worker takes a chunk and
        // leaves the rest to the backlog.
        for n in 0..half {
            want(&mut state, key([91, n, 0, 0]), window);
        }
        let room = state.first_use.capacity();
        let mut chunk = Vec::new();
        state.next_chunk(&mut chunk, crate::RASTER_CHUNK);
        assert!(state.first_use.is_empty());
        assert_eq!(state.first_use.capacity(), room);
        assert_eq!(state.backlog.len(), half as usize - crate::RASTER_CHUNK);
        // The next frame asks for the other half before the worker's chunk
        // is done (no `keep_room` between): no frame grew a table.
        for n in 0..half {
            want(&mut state, key([92, n, 0, 0]), window);
        }
        assert_eq!(state.stats.frame_grows, 0);
        // A frame past the room grows one, counted.
        for n in 0..room as u32 {
            want(&mut state, key([93, n, 0, 0]), window);
        }
        assert!(state.stats.frame_grows > 0);
    }

    /// Place `key` of `size` bytes synchronously in `state`: returns its id.
    fn place_key(state: &mut AtlasState, k: GlyphKeyBits, size: [u16; 2]) -> u32 {
        let bytes = u64::from(size[0]) * u64::from(size[1]);
        let (id, _) = state
            .begin(k, &raster(size), false)
            .expect("room")
            .expect("block");
        state.finish(id, bytes, true).expect("finish");
        id
    }

    #[test]
    fn clock_eviction_gives_referenced_entries_a_second_chance_and_never_evicts_pinned() {
        // Heap holds 3 blocks of 32 bytes (96 B).
        let mut state = state(96);
        let [k_pinned, k_warm, k_cold, k_new, k_new2] =
            [1, 2, 3, 4, 5].map(|n| key([200, n, 0, 0]));
        let id_pinned = place_key(&mut state, k_pinned, [4, 8]); // 32 B
        let id_warm = place_key(&mut state, k_warm, [4, 8]); // 32 B
        let id_cold = place_key(&mut state, k_cold, [4, 8]); // 32 B

        // Pin `k_pinned` (refs = 1); mark `k_warm` referenced (unpinned, second chance);
        // leave `k_cold` unreferenced (e.g. prewarmed / never shown).
        state.retain(id_pinned);
        state.retain(id_warm);
        state.release(id_warm);
        assert!(state.pinned_bits.get(id_pinned));
        assert!(!state.pinned_bits.get(id_warm) && state.referenced_bits.get(id_warm));
        assert!(!state.pinned_bits.get(id_cold) && !state.referenced_bits.get(id_cold));

        // Placing `k_new` must evict `k_cold` first, sparing both `k_pinned` and `k_warm`.
        let id_new = place_key(&mut state, k_new, [4, 8]);
        state.retain(id_new);
        assert_eq!(
            look(&state, k_cold),
            None,
            "cold unreferenced evicted first"
        );
        assert!(matches!(
            look(&state, k_warm),
            Some(Lookup::Resident { .. })
        ));
        assert!(matches!(
            look(&state, k_pinned),
            Some(Lookup::Resident { .. })
        ));
        assert_eq!(state.stats.evicted, 1);

        // Now `k_pinned` (pinned), `k_new` (pinned), and `k_warm` (unpinned,
        // referenced bit cleared on pass 1 or still set -> cleared then evicted on pass 2).
        let id_new2 = place_key(&mut state, k_new2, [4, 8]);
        state.retain(id_new2);
        assert_eq!(look(&state, k_warm), None, "warm evicted on second chance");
        assert!(matches!(
            look(&state, k_pinned),
            Some(Lookup::Resident { .. })
        ));
        assert!(matches!(look(&state, k_new), Some(Lookup::Resident { .. })));
        assert_eq!(state.stats.evicted, 2);

        // All 3 blocks are now pinned: a fourth must fail with AtlasFull and
        // evict none of the pinned entries.
        let overflow = key([200, 6, 0, 0]);
        assert_eq!(
            state.begin(overflow, &raster([4, 8]), false),
            Err(GlyphUnplaced::AtlasFull)
        );
        assert_eq!(state.stats.evicted, 2);
        assert_eq!(state.stats.atlas_full, 1);
        state.alloc.check_invariants();
    }

    /// Place `raster` for `k` synchronously in `state`: its id and block.
    fn place_raster(
        state: &mut AtlasState,
        k: GlyphKeyBits,
        raster: &GlyphRaster<'_>,
    ) -> (u32, u32) {
        let (id, location) = state.begin(k, raster, false).expect("room").expect("block");
        let bytes = raster_bytes(raster.size, raster.format);
        state.finish(id, bytes, true).expect("finish");
        (id, location)
    }

    /// Whether `k` is resident.
    fn resident(state: &AtlasState, k: GlyphKeyBits) -> bool {
        matches!(look(state, k), Some(Lookup::Resident { .. }))
    }

    #[test]
    fn an_rgba_raster_takes_four_bytes_a_texel_and_keeps_its_format() {
        let mut state = budgeted(256, 1024);
        let [plain, color] = [1, 2].map(|n| key([300, n, 0, 0]));
        let (_, at) = place_raster(&mut state, plain, &raster([4, 4]));
        assert_eq!((at, state.stats.heap_used), (0, 16), "a byte a texel");
        let (id, at) = place_raster(&mut state, color, &rgba([4, 4]));
        assert_eq!((at, state.stats.heap_used), (16, 80), "a word a texel");
        assert_eq!(
            look(&state, color),
            Some(Lookup::Resident {
                id,
                location: 16,
                size: [4, 4],
                bearing: [1, -9],
                format: SlotFormat::Rgba8,
            })
        );
        let counted = state.stats;
        assert_eq!(
            (
                counted.color_resident,
                counted.color_bytes,
                counted.raster_bytes,
                counted.rgba_budget
            ),
            (1, 64, 80, 1024)
        );
        // A heap of 48 bytes holds 4 × 4 coverage texels, not RGBA ones;
        // an RGBA raster past `u32` bytes is too large, not wrapped.
        let mut small = budgeted(48, 48);
        assert_eq!(
            small.begin(key([300, 3, 0, 0]), &rgba([4, 4]), false),
            Err(GlyphUnplaced::TooLarge)
        );
        assert_eq!(
            small.begin(key([300, 4, 0, 0]), &rgba([u16::MAX, u16::MAX]), false),
            Err(GlyphUnplaced::TooLarge)
        );
        assert!(
            small
                .begin(key([300, 5, 0, 0]), &raster([4, 4]), false)
                .expect("room")
                .is_some()
        );
        // An empty RGBA raster takes no block and counts as no RGBA bytes.
        let empty = key([300, 6, 0, 0]);
        assert_eq!(state.begin(empty, &rgba([0, 3]), false), Ok(None));
        assert!(resident(&state, empty));
        assert_eq!((state.stats.color_resident, state.stats.heap_used), (1, 80));
        // Evicted, its gauges give its block back.
        let report = state.trim(true);
        assert_eq!((report.evicted, report.freed_bytes), (2, 80));
        let counted = state.stats;
        assert_eq!((counted.color_resident, counted.color_bytes), (0, 0));
        assert!(!state.color_bits.get(id));
        state.alloc.check_invariants();
    }

    /// Four 64-byte blocks in a 256-byte heap with an RGBA budget of
    /// `budget`: coverage, RGBA, RGBA, coverage (ids 0 to 3, in heap
    /// order), none shown or referenced.
    fn mixed(budget: u64) -> (AtlasState, [GlyphKeyBits; 4]) {
        let mut state = budgeted(256, budget);
        let keys = [1, 2, 3, 4].map(|n| key([301, n, 0, 0]));
        for (n, &k) in keys.iter().enumerate() {
            let raster = if n == 1 || n == 2 {
                rgba([4, 4])
            } else {
                raster([8, 8])
            };
            let (id, at) = place_raster(&mut state, k, &raster);
            assert_eq!((id, at), (n as u32, 64 * n as u32));
        }
        assert_eq!(state.stats.color_bytes, 128);
        (state, keys)
    }

    #[test]
    fn past_the_rgba_budget_a_sweep_evicts_rgba_entries_before_coverage() {
        let (mut state, [plain, first, second, _]) = mixed(64);
        // 128 RGBA bytes against a budget of 64: an RGBA entry goes,
        // though CLOCK reaches the coverage entry first.
        let new = key([301, 9, 0, 0]);
        place_raster(&mut state, new, &raster([8, 8]));
        assert!(resident(&state, plain), "coverage kept");
        assert!(!resident(&state, first), "RGBA evicted");
        assert_eq!(state.stats.color_bytes, 64);
        // Within the budget, the sweep takes either format: CLOCK's next.
        place_raster(&mut state, key([301, 10, 0, 0]), &raster([8, 8]));
        assert!(!resident(&state, plain) && resident(&state, second));
        // An RGBA raster that would take the RGBA bytes past the budget
        // evicts an RGBA entry, though coverage is as cold.
        let (mut state, [plain, first, _, last]) = mixed(128);
        place_raster(&mut state, key([301, 11, 0, 0]), &rgba([4, 4]));
        assert!(resident(&state, plain) && resident(&state, last));
        assert!(!resident(&state, first));
        assert_eq!(
            (state.stats.color_resident, state.stats.color_bytes),
            (2, 128)
        );
        state.alloc.check_invariants();
    }

    #[test]
    fn within_the_rgba_budget_the_sweep_is_plain_clock() {
        // The positive control of the test above: a budget of 128 holds
        // both RGBA entries, so the coldest entry in CLOCK order goes.
        let (mut state, [plain, first, ..]) = mixed(128);
        place_raster(&mut state, key([301, 9, 0, 0]), &raster([8, 8]));
        assert!(!resident(&state, plain) && resident(&state, first));
        assert_eq!(state.stats.evicted, 1);
    }

    #[test]
    fn the_rgba_first_sweep_stops_once_within_the_budget() {
        // 128 RGBA bytes against 100: a 128-byte raster evicts the first
        // RGBA entry (64 bytes left, within the budget), then CLOCK's next
        // cold entry, the coverage block beside it, not the other RGBA one.
        let (mut state, [plain, first, second, last]) = mixed(100);
        let (_, at) = place_raster(&mut state, key([301, 9, 0, 0]), &raster([8, 16]));
        assert_eq!(at, 0, "the two freed blocks, merged");
        assert!(!resident(&state, plain) && !resident(&state, first));
        assert!(resident(&state, second) && resident(&state, last));
        assert_eq!(state.stats.evicted, 2);
        state.alloc.check_invariants();
    }

    #[test]
    fn no_sweep_evicts_a_pinned_entry_and_rgba_first_falls_back_to_coverage() {
        let (mut state, [plain, first, second, last]) = mixed(0);
        let pinned = state.map[&MapKey(first)];
        state.retain(pinned);
        // Over a budget of 0, the RGBA-first sweep passes the pinned entry.
        let a = place_raster(&mut state, key([301, 9, 0, 0]), &raster([8, 8])).0;
        state.retain(a);
        assert!(resident(&state, first) && !resident(&state, second));
        // Every RGBA entry left is pinned: the sweep over either format.
        let b = place_raster(&mut state, key([301, 10, 0, 0]), &raster([8, 8])).0;
        state.retain(b);
        assert!(resident(&state, first) && !resident(&state, plain));
        let c = place_raster(&mut state, key([301, 11, 0, 0]), &rgba([4, 4])).0;
        state.retain(c);
        assert!(!resident(&state, last));
        // All pinned: refused for room, and nothing pinned evicted.
        assert_eq!(
            state.begin(key([301, 12, 0, 0]), &rgba([4, 4]), false),
            Err(GlyphUnplaced::AtlasFull)
        );
        assert!(resident(&state, first));
        assert_eq!((state.stats.evicted, state.stats.atlas_full), (3, 1));
        state.alloc.check_invariants();
    }

    #[test]
    fn the_rgba_budget_never_refuses_a_raster() {
        // Pinned RGBA rasters past the budget all take free heap space.
        let mut state = budgeted(256, 16);
        for n in 0..4 {
            let (id, _) = place_raster(&mut state, key([302, n, 0, 0]), &rgba([4, 4]));
            state.retain(id);
        }
        assert_eq!(
            (state.stats.color_resident, state.stats.color_bytes),
            (4, 256)
        );
        assert_eq!((state.stats.evicted, state.stats.atlas_full), (0, 0));
        // With only an unpinned coverage entry to give, an RGBA raster
        // past the budget takes its room.
        let mut state = budgeted(128, 0);
        let plain = key([302, 8, 0, 0]);
        place_raster(&mut state, plain, &raster([8, 8]));
        let held = place_raster(&mut state, key([302, 9, 0, 0]), &rgba([4, 4])).0;
        state.retain(held);
        let (_, at) = place_raster(&mut state, key([302, 10, 0, 0]), &rgba([4, 4]));
        assert_eq!(at, 0);
        assert!(!resident(&state, plain));
        assert_eq!(state.stats.atlas_full, 0);
    }

    #[test]
    fn the_default_rgba_budget_is_a_quarter_of_the_heap() {
        assert_eq!(state(256).stats.rgba_budget, 64);
        assert_eq!(default_rgba_budget(DEFAULT_HEAP_BYTES), 1 << 20);
    }

    #[test]
    fn the_rgba_sweep_gives_a_second_chance_to_rgba_entries_only() {
        // Coverage and RGBA shown once (referenced), then a cold RGBA
        // entry and a cold coverage one; a budget of 0.
        let mut state = budgeted(256, 0);
        let [plain, warm, cold, last] = [1, 2, 3, 4].map(|n| key([304, n, 0, 0]));
        let plain_id = place_raster(&mut state, plain, &raster([8, 8])).0;
        let warm_id = place_raster(&mut state, warm, &rgba([4, 4])).0;
        place_raster(&mut state, cold, &rgba([4, 4]));
        place_raster(&mut state, last, &raster([8, 8]));
        for id in [plain_id, warm_id] {
            state.retain(id);
            state.release(id);
        }
        // The cold RGBA entry goes; the warm one keeps its second chance.
        place_raster(&mut state, key([304, 9, 0, 0]), &raster([8, 8]));
        assert!(!resident(&state, cold) && resident(&state, warm));
        // Next, the warm one spends it and goes. The RGBA sweep passed
        // the coverage entry without taking its second chance.
        place_raster(&mut state, key([304, 10, 0, 0]), &raster([8, 8]));
        assert!(!resident(&state, warm));
        assert!(resident(&state, plain) && resident(&state, last));
        assert!(state.referenced_bits.get(plain_id), "its second chance");
        assert_eq!(state.stats.color_bytes, 0);
    }

    #[test]
    fn the_rgba_sweep_keeps_its_own_cursor_across_words() {
        // Coverage ids 0 to 63 (bit set word 0), RGBA ids 64 and 65 (word
        // 1), coverage ids 66 to 129 (words 1 and 2): 16 bytes each, the
        // heap full, a budget of 0.
        let mut state = budgeted(130 * 16, 0);
        let keys: Vec<_> = (0..130).map(|n| key([305, n, 0, 0])).collect();
        for (n, &k) in keys.iter().enumerate() {
            let raster = if n == 64 || n == 65 {
                rgba([2, 2])
            } else {
                raster([4, 4])
            };
            assert_eq!(place_raster(&mut state, k, &raster).0, n as u32);
        }
        // Two coverage rasters take the RGBA entries' room: the RGBA
        // sweep's cursor moves past word 1, the plain sweep's stays.
        let new = [200, 201].map(|n| key([305, n, 0, 0]));
        place_raster(&mut state, new[0], &raster([4, 4]));
        assert_eq!((state.color_clock_word, state.clock_word), (1, 0));
        place_raster(&mut state, new[1], &raster([4, 4]));
        assert_eq!((state.color_clock_word, state.clock_word), (2, 0));
        assert!(!resident(&state, keys[64]) && !resident(&state, keys[65]));
        // Within the budget, the plain sweep starts at its own cursor and
        // takes the oldest cold entry, not one in word 2.
        place_raster(&mut state, key([305, 202, 0, 0]), &raster([4, 4]));
        assert!(!resident(&state, keys[0]));
        assert!(resident(&state, keys[128]) && resident(&state, keys[129]));
        assert!(new.iter().all(|&k| resident(&state, k)));
    }

    #[test]
    fn once_within_the_budget_the_rgba_sweep_takes_no_second_chance() {
        // A cold RGBA entry, a warm one (shown once), then two cold
        // coverage entries: 64 bytes each, a budget of 100.
        let mut state = budgeted(256, 100);
        let [cold, warm, plain, last] = [1, 2, 3, 4].map(|n| key([306, n, 0, 0]));
        place_raster(&mut state, cold, &rgba([4, 4]));
        let warm_id = place_raster(&mut state, warm, &rgba([4, 4])).0;
        place_raster(&mut state, plain, &raster([8, 8]));
        place_raster(&mut state, last, &raster([8, 8]));
        state.retain(warm_id);
        state.release(warm_id);
        // A 128-byte raster: the cold RGBA entry goes (64 bytes left,
        // within the budget) but frees too little. The warm one keeps its
        // second chance, so plain CLOCK takes both coverage entries.
        let (_, at) = place_raster(&mut state, key([306, 9, 0, 0]), &raster([8, 16]));
        assert_eq!(at, 128, "the coverage blocks, merged");
        assert!(!resident(&state, cold) && resident(&state, warm));
        assert!(!resident(&state, plain) && !resident(&state, last));
        assert!(state.referenced_bits.get(warm_id), "its second chance");
        assert_eq!((state.stats.evicted, state.stats.color_bytes), (3, 64));
        state.alloc.check_invariants();
    }

    #[test]
    fn an_rgba_sweep_stopped_at_the_budget_resumes_from_the_word_it_reached() {
        // 16-byte blocks, the heap full, a budget of 32: coverage ids 0
        // and 1, a warm RGBA id 2, coverage ids 3 to 63 (word 0); a cold
        // RGBA id 64, coverage id 65 and a cold RGBA id 66 (word 1).
        let mut state = budgeted(67 * 16, 32);
        let keys: Vec<_> = (0..67).map(|n| key([307, n, 0, 0])).collect();
        for (n, &k) in keys.iter().enumerate() {
            let raster = if matches!(n, 2 | 64 | 66) {
                rgba([2, 2])
            } else {
                raster([4, 4])
            };
            assert_eq!(place_raster(&mut state, k, &raster).0, n as u32);
        }
        state.retain(2);
        state.release(2);
        // A 32-byte coverage raster, 48 RGBA bytes: the RGBA sweep passes
        // id 2 (its second chance spent) and stops at id 64, 32 bytes left,
        // though that frees too little; plain CLOCK frees ids 0 and 1.
        let (_, at) = place_raster(&mut state, key([307, 100, 0, 0]), &raster([4, 8]));
        assert_eq!(at, 0);
        assert!(!resident(&state, keys[64]) && resident(&state, keys[66]));
        assert!(resident(&state, keys[2]) && !state.referenced_bits.get(2));
        assert_eq!(state.color_clock_word, 1, "the word it reached");
        // A filler takes id 64's room. The next RGBA raster takes the RGBA
        // bytes past the budget again: the sweep goes on from word 1 and
        // evicts id 66, not id 2, which it passed before.
        place_raster(&mut state, key([307, 101, 0, 0]), &raster([4, 4]));
        assert_eq!(state.stats.heap_used, 67 * 16);
        let (_, at) = place_raster(&mut state, key([307, 102, 0, 0]), &rgba([2, 2]));
        assert_eq!(at, 66 * 16);
        assert!(resident(&state, keys[2]) && !resident(&state, keys[66]));
        assert_eq!(state.stats.color_bytes, 32);
        state.alloc.check_invariants();
    }

    /// Pinned as it stands: over the budget with every
    /// RGBA entry released at a submission still in flight, the RGBA sweep
    /// finds nothing it may take, and plain CLOCK takes the cold coverage
    /// entry; no poll comes first (the attempt polls only when nothing was
    /// allocated). On macOS each frame's `begin()` polls the last
    /// submission, so the window is mostly shut; a poll before the plain
    /// sweep would be capped once a worker chunk.
    #[test]
    fn over_the_budget_with_every_rgba_entry_in_flight_coverage_goes() {
        // Two RGBA entries of 64 bytes, a budget of 64, one cold coverage
        // entry of 64: 192 of 256 bytes.
        let mut state = budgeted(256, 64);
        state.record_submission(1);
        let [first, second, plain] = [1, 2, 3].map(|n| key([308, n, 0, 0]));
        for k in [first, second] {
            let id = place_raster(&mut state, k, &rgba([4, 4])).0;
            state.retain(id);
            state.mark_shown(id);
            state.release(id);
            assert_eq!(state.release_submission[id as usize], 1, "in flight");
        }
        place_raster(&mut state, plain, &raster([8, 8]));
        assert_eq!(state.stats.color_bytes, 128, "over the budget");
        // A 128-byte raster needs 64 more bytes.
        let (_, at) = place_raster(&mut state, key([308, 9, 0, 0]), &raster([8, 16]));
        assert_eq!(at, 128, "the coverage block and the free tail");
        assert!(resident(&state, first) && resident(&state, second));
        assert!(!resident(&state, plain));
        assert_eq!((state.stats.evicted, state.stats.color_bytes), (1, 128));
        state.alloc.check_invariants();
    }

    #[test]
    fn deferred_frees_hold_in_flight_blocks_until_submission_retires() {
        let mut state = state(64);
        state.record_submission(1);
        let k1 = key([210, 1, 0, 0]);
        let k2 = key([210, 2, 0, 0]);
        let k3 = key([210, 3, 0, 0]);

        let id1 = place_key(&mut state, k1, [4, 8]); // 32 B
        state.retain(id1);
        state.mark_shown(id1);
        let id2 = place_key(&mut state, k2, [4, 8]); // 32 B
        state.retain(id2);
        state.mark_shown(id2);

        // Window unpins `k1` while submission 1 is still in flight on the GPU.
        state.release(id1);
        assert_eq!(state.release_submission[id1 as usize], 1);

        // `k3` cannot immediately overwrite `k1`'s in-flight block.
        assert_eq!(
            state.begin(k3, &raster([4, 8]), false),
            Err(GlyphUnplaced::AtlasFull),
            "in-flight block must not be overwritten before submission 1 retires"
        );
        assert_eq!(state.stats.evicted, 0);

        // Explicit trim evicts `k1` into `deferred_frees` without freeing into HeapAlloc yet.
        let trimmed = state.trim(true);
        assert_eq!(
            (trimmed.evicted, trimmed.freed_bytes, trimmed.deferred_bytes),
            (1, 0, 32)
        );
        assert_eq!(state.deferred_frees.len(), 1);
        assert_eq!(
            state.stats.heap_used, 64,
            "block still held until submission completes"
        );

        // Once submission 1 retires, the block returns to HeapAlloc and
        // `k3`'s transient `AtlasFull` entry is cleared automatically.
        assert_eq!(state.retire_submission(1), 32);
        assert!(state.deferred_frees.is_empty());
        assert_eq!(state.stats.heap_used, 32);
        assert_eq!(look(&state, k3), None, "retire clears transient AtlasFull");
        let id3 = place_key(&mut state, k3, [4, 8]);
        assert!(matches!(state.lookup(id3), Lookup::Resident { .. }));
        state.alloc.check_invariants();
    }

    #[test]
    fn transient_atlas_full_recovers_after_in_flight_submission_retires() {
        let mut state = state(32);
        state.record_submission(1);
        let k1 = key([211, 1, 0, 0]);
        let k2 = key([211, 2, 0, 0]);

        // Fill heap completely with `k1`, show it on GPU, then unpin while sub 1 is in flight.
        let id1 = place_key(&mut state, k1, [4, 8]); // 32 B
        state.retain(id1);
        state.mark_shown(id1);
        state.release(id1);
        assert_eq!(state.release_submission[id1 as usize], 1);

        // `k2` hits transient `AtlasFull` while `k1` stays resident (deferred_frees empty).
        assert_eq!(
            state.begin(k2, &raster([4, 8]), false),
            Err(GlyphUnplaced::AtlasFull)
        );
        assert!(state.deferred_frees.is_empty());
        assert_eq!(state.atlas_full_entries, 1);
        assert_eq!(look(&state, k2), Some(Lookup::Unplaced));

        // Retiring submission 1 unlocks `k1` and automatically clears `k2`'s AtlasFull entry
        // even though `deferred_frees` was empty.
        assert_eq!(state.retire_submission(1), 0);
        assert_eq!(state.atlas_full_entries, 0);
        assert_eq!(look(&state, k2), None);

        // Re-placing `k2` now evicts `k1` and succeeds.
        let id2 = place_key(&mut state, k2, [4, 8]);
        assert!(matches!(state.lookup(id2), Lookup::Resident { .. }));
        assert_eq!(state.stats.evicted, 1);
        state.alloc.check_invariants();
    }

    #[test]
    fn deferred_frees_reclaim_out_of_order_submissions_without_hol_blocking() {
        let mut state = state(64);
        let k_new = key([212, 1, 0, 0]); // index 0 -> released at newer submission 5
        let k_old = key([212, 2, 0, 0]); // index 1 -> released at older submission 2

        let id_new = place_key(&mut state, k_new, [4, 8]); // 32 B
        state.retain(id_new);
        state.mark_shown(id_new);
        let id_old = place_key(&mut state, k_old, [4, 8]); // 32 B
        state.retain(id_old);
        state.mark_shown(id_old);

        // Unpin index 1 at submission 2, then index 0 at submission 5.
        state.record_submission(2);
        state.release(id_old);
        state.record_submission(5);
        state.release(id_new);
        assert_eq!(state.release_submission[id_old as usize], 2);
        assert_eq!(state.release_submission[id_new as usize], 5);

        // `trim(true)` visits index 0 before index 1, queuing `[sub=5, sub=2]`.
        let trimmed = state.trim(true);
        assert_eq!((trimmed.evicted, trimmed.deferred_bytes), (2, 64));
        assert_eq!(state.deferred_frees.len(), 2);
        assert_eq!(state.deferred_frees[0].submission, 5);
        assert_eq!(state.deferred_frees[1].submission, 2);

        // Retiring submission 2 must immediately reclaim index 1's 32 B without waiting on sub 5.
        assert_eq!(state.retire_submission(2), 32);
        assert_eq!(state.deferred_frees.len(), 1);
        assert_eq!(state.deferred_frees[0].submission, 5);
        assert_eq!(state.stats.heap_used, 32);

        // Retiring submission 5 reclaims the remaining 32 B.
        assert_eq!(state.retire_submission(5), 32);
        assert!(state.deferred_frees.is_empty());
        assert_eq!(state.stats.heap_used, 0);
        state.alloc.check_invariants();
    }

    #[test]
    fn explicit_trim_reclaims_cold_and_allows_atlas_full_retry() {
        let mut state = state(64);
        let k_pin = key([220, 1, 0, 0]);
        let k_cold = key([220, 2, 0, 0]);
        let k_warm = key([220, 3, 0, 0]);
        let k_full = key([220, 4, 0, 0]);

        let id_pin = place_key(&mut state, k_pin, [4, 4]); // 16 B
        state.retain(id_pin);
        let _id_cold = place_key(&mut state, k_cold, [4, 4]); // 16 B (unreferenced)
        let id_warm = place_key(&mut state, k_warm, [4, 8]); // 32 B (warm, unpinned)
        state.retain(id_warm);
        state.release(id_warm);

        // Trim without `include_referenced` reclaims only cold, keeping pinned + warm.
        let r1 = state.trim(false);
        assert_eq!((r1.evicted, r1.freed_bytes), (1, 16));
        assert_eq!(look(&state, k_cold), None);
        assert!(matches!(
            look(&state, k_warm),
            Some(Lookup::Resident { .. })
        ));
        assert!(matches!(look(&state, k_pin), Some(Lookup::Resident { .. })));

        // Pin warm, force AtlasFull on k_full, unpin warm, then trim(true) allows retry.
        state.retain(id_warm);
        assert_eq!(
            state.begin(k_full, &raster([4, 12]), false),
            Err(GlyphUnplaced::AtlasFull),
            "48 B needed, only 16 B free"
        );
        state.release(id_warm);
        let r2 = state.trim(true);
        assert_eq!((r2.evicted, r2.freed_bytes), (1, 32));
        assert_eq!(
            look(&state, k_full),
            None,
            "AtlasFull entry cleared by trim"
        );
        let id_full = place_key(&mut state, k_full, [4, 12]);
        assert!(matches!(state.lookup(id_full), Lookup::Resident { .. }));
        state.alloc.check_invariants();
    }

    #[test]
    fn abandoned_fling_drops_requests_past_budget_and_recycles_entries() {
        let mut state = state(4 << 20);
        let window = state.join(Arc::new(GlyphWaiter::new()));

        // Simulate a fling abandoning far more first uses than ABANDONED_PREWARM_CAP.
        let total = (ABANDONED_PREWARM_CAP + 800) as u32;
        for n in 0..total {
            state.request(key([230, n, 0, 0]), window);
        }
        let mut chunk = Vec::new();
        while state.next_chunk(&mut chunk, crate::RASTER_CHUNK) {}
        // Prewarm queue is strictly capped at ABANDONED_PREWARM_CAP, excess dropped.
        assert_eq!(state.stats.abandoned, u64::from(total));
        assert_eq!(state.stats.abandoned_dropped, 800);
        assert!(state.prewarm.len() <= ABANDONED_PREWARM_CAP);
        assert!(!state.free_entries.is_empty(), "dropped entries recycled");
        assert_eq!(state.stats.entries as usize, state.map.len());

        // Re-requesting a dropped key queues cleanly as a fresh first use and reuses a slot.
        let entries_before = state.entries.len();
        let dropped_key = key([230, total - 1, 0, 0]);
        assert_eq!(look(&state, dropped_key), None);
        let (lookup, queued) = want(&mut state, dropped_key, window);
        assert!(matches!(lookup, Lookup::Pending { .. }) && queued);
        assert_eq!(
            state.entries.len(),
            entries_before,
            "reused recycled entry slot without growing table"
        );
    }

    /// `atlas/clock_sweep_8k`: scanning 8,192 dense bitset entries with
    /// `trailing_zeros` (all 128 words scanned before finding a victim at
    /// the tail) must stay at or under 2 us in release builds.
    #[test]
    fn atlas_clock_sweep_8k() {
        const N: u32 = 8_192;
        let mut state = state(N * 32);
        for i in 0..N {
            let id = place_key(&mut state, key([240, i, 0, 0]), [4, 8]); // 32 B each
            if i + 1 < N {
                state.retain(id);
            } else {
                // Only the final entry (word 127, bit 63) is unpinned & warm,
                // forcing a full 2-pass 128-word CLOCK scan every round.
                state.retain(id);
                state.release(id);
            }
        }
        assert_eq!(state.stats.heap_used, u64::from(N * 32));

        let mut best_ns = u128::MAX;
        let mut total_ns = 0u128;
        const ROUNDS: u32 = 32;
        for r in 0..ROUNDS {
            state.clock_word = 0;
            let victim_key = key([240, N + r, 0, 0]);
            let start = std::time::Instant::now();
            let off = state.evict_for(32, 0).expect("tail entry evicted");
            let ns = start.elapsed().as_nanos();
            best_ns = best_ns.min(ns);
            total_ns += ns;
            // Re-occupy the freed 32-byte block with a warm unpinned entry at the
            // same tail index (popped straight from `free_entries`) for the next round.
            state.alloc.free(off);
            let id = place_key(&mut state, victim_key, [4, 8]);
            state.retain(id);
            state.release(id);
        }
        let min_micros = best_ns as f64 / 1_000.0;
        let avg_micros = (total_ns as f64 / f64::from(ROUNDS)) / 1_000.0;
        eprintln!("atlas/clock_sweep_8k: best_us={min_micros:.3} mean_us={avg_micros:.3}");
        #[cfg(not(debug_assertions))]
        assert!(
            min_micros <= 2.0,
            "CLOCK sweep 8k best {min_micros:.3} us exceeded 2 us target"
        );
        state.alloc.check_invariants();
    }

    /// `atlas/rgba_sweep_8k`: the lock hold an RGBA raster pays past the
    /// budget when every resident RGBA entry is pinned. 8,191 pinned RGBA
    /// entries and one warm coverage entry at the tail: the RGBA sweep
    /// scans all 128 words twice and finds nothing, then the plain sweep
    /// scans them twice to the tail. Two full scans under the atlas lock;
    /// at or under 4 µs (twice the plain bound) in release builds.
    #[test]
    fn atlas_rgba_sweep_8k() {
        const N: u32 = 8_192;
        let mut state = budgeted(N * 32, 64);
        for i in 0..N - 1 {
            let id = place_raster(&mut state, key([241, i, 0, 0]), &rgba([2, 4])).0; // 32 B
            state.retain(id);
        }
        let tail = place_key(&mut state, key([241, N - 1, 0, 0]), [4, 8]);
        state.retain(tail);
        state.release(tail);
        assert_eq!(state.stats.heap_used, u64::from(N * 32));
        assert_eq!(state.stats.color_bytes, u64::from((N - 1) * 32));

        let mut best_ns = u128::MAX;
        let mut total_ns = 0u128;
        const ROUNDS: u32 = 32;
        for r in 0..ROUNDS {
            (state.clock_word, state.color_clock_word) = (0, 0);
            let start = std::time::Instant::now();
            let off = state.evict_for(32, 32).expect("the coverage entry goes");
            let ns = start.elapsed().as_nanos();
            best_ns = best_ns.min(ns);
            total_ns += ns;
            state.alloc.free(off);
            let id = place_key(&mut state, key([241, N + r, 0, 0]), [4, 8]);
            state.retain(id);
            state.release(id);
        }
        assert_eq!(
            state.stats.color_bytes,
            u64::from((N - 1) * 32),
            "no RGBA entry went"
        );
        let min_micros = best_ns as f64 / 1_000.0;
        let avg_micros = (total_ns as f64 / f64::from(ROUNDS)) / 1_000.0;
        eprintln!("atlas/rgba_sweep_8k: best_us={min_micros:.3} mean_us={avg_micros:.3}");
        #[cfg(not(debug_assertions))]
        assert!(
            min_micros <= 4.0,
            "RGBA sweep 8k best {min_micros:.3} us exceeded 4 us"
        );
        state.alloc.check_invariants();
    }
}
