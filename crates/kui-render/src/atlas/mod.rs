//! The glyph atlas: the device's one heap of coverage rasters, which every
//! window draws from, the map from a glyph's key to its raster, and each
//! window's slot table into it ([`SlotTable`]).
//!
//! - **The heap** is one storage buffer of `u32` words at
//!   `bindings::GLYPH_HEAP`, made whole with the device (4 MB by default,
//!   [`DEFAULT_HEAP_BYTES`]). A glyph's coverage is one block of w × h
//!   bytes, rows top to bottom, four to a word, low byte first; blocks are
//!   16-byte aligned, so no two glyphs share a word (`heap`). On the mapped
//!   route the heap is a persistently mapped buffer written in place, at
//!   most 64 KB a time under its guard; on the degraded route it is written
//!   with `queue.write_buffer`.
//! - **The key map**: one mutex over the map from a glyph's key
//!   ([`GlyphKeyBits`]) to its entry: where its raster is, its size and
//!   bearing, whether it is resident, and how many window slots show it.
//!   A raster goes into a fresh block outside the lock, then a
//!   `fence(SeqCst)` (on x86-64 an `mfence`, which drains the
//!   write-combining buffers a mapped buffer's stores sit in), then it is
//!   marked resident under the lock. A frame thread that finds the entry
//!   resident takes the same lock after that, so the bytes are written
//!   before it names them in its slot table, and before its submission
//!   reads them. The map and the entries are reserved from the heap's
//!   size ([`reserved_entries`]); a heap of smaller glyphs grows them on
//!   a writer's thread, under the lock.
//! - **Writers.** Only the test fill writes the heap yet
//!   ([`crate::DeviceShared::fill_glyph`], `testing`). A writer holds the
//!   writer lock from taking the block to marking it resident (the state
//!   lock is taken inside it, never the other way), so a second writer of
//!   the same key finds it resident or unplaced, never half written. No
//!   frame thread writes the heap or takes the writer lock: a frame thread
//!   only looks keys up and counts references, and only on a frame whose
//!   delta assigns or resets slots.
//!
//! A raster that cannot be placed (the heap is full, or it is larger than
//! the heap) is counted once and its entry says so: every slot assigned to
//! it draws nothing, with no retry.

mod heap;
mod slots;

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::{Mutex, MutexGuard};

use kui_records::GlyphKeyBits;

use crate::device::{LockWaits, lock_counted};
use crate::upload::UploadRoute;
use crate::upload::mapped::MappedSlab;
use heap::HeapAlloc;

pub use slots::GlyphStats;
pub(crate) use slots::SlotTable;

/// The glyph heap's size when [`crate::DeviceOptions`] names none: 4 MB.
/// A 13 px ASCII set takes about 10 KB at 1x and 40 KB at 2x.
pub const DEFAULT_HEAP_BYTES: u64 = 4 << 20;

/// Entries the key map holds room for when the device is made for a heap
/// of `bytes`: one for every 512 heap bytes (8,192 for the default heap;
/// a 13 px Latin glyph takes about 100 bytes at 1x and 400 at 2x), from
/// 1,024 to 65,536 (about 4 MB of map and entries). More grow the map, on
/// a writer's thread only.
fn reserved_entries(bytes: u64) -> usize {
    usize::try_from(bytes / 512)
        .unwrap_or(usize::MAX)
        .clamp(1024, 65_536)
}

/// A glyph's coverage raster, as a rasterizer gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRaster<'a> {
    /// w and h, device pixels.
    pub size: [u16; 2],
    /// The offset from the glyph's whole device pixel to the raster's
    /// top-left, x and y, y down, device pixels.
    pub bearing: [i16; 2],
    /// w × h coverage bytes, rows top to bottom.
    pub coverage: &'a [u8],
}

/// Why a glyph's raster is not in the atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphUnplaced {
    /// The heap had no room left for it.
    AtlasFull,
    /// It is larger than the whole heap.
    TooLarge,
    /// Its coverage is not w × h bytes (no entry is made).
    Malformed,
    /// The heap could not be written: the device is lost.
    Lost,
}

impl std::fmt::Display for GlyphUnplaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::AtlasFull => "the glyph heap is full",
            Self::TooLarge => "the glyph is larger than the glyph heap",
            Self::Malformed => "the coverage is not width x height bytes",
            Self::Lost => "the device is lost",
        })
    }
}

impl std::error::Error for GlyphUnplaced {}

/// The device's glyph atlas, cumulative counters and gauges.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AtlasStats {
    /// Gauge: glyphs with an entry, resident, being written or unplaced.
    pub entries: u32,
    /// Gauge: of those, the resident ones.
    pub resident: u32,
    /// Gauge: entries at least one window's slot shows.
    pub referenced: u32,
    /// Gauge: heap bytes the blocks hold.
    pub heap_used: u64,
    /// The heap's size in bytes.
    pub heap_bytes: u64,
    /// Rasters written into the heap.
    pub rasters: u64,
    /// Their coverage bytes.
    pub raster_bytes: u64,
    /// Glyphs not placed because the heap was full.
    pub atlas_full: u64,
    /// Glyphs not placed because they are larger than the heap.
    pub too_large: u64,
    /// Rasters refused as malformed.
    pub malformed: u64,
    /// Rasters whose heap write failed (a lost device).
    pub lost: u64,
}

/// An entry's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Its block is being written: slots assigned to it wait.
    #[cfg_attr(
        not(feature = "testing"),
        expect(
            dead_code,
            reason = "only the test fill writes rasters until the raster worker"
        )
    )]
    Writing,
    /// Its raster is in the heap.
    Resident,
    /// It has no raster, and never will, for this reason.
    Unplaced(GlyphUnplaced),
}

/// One glyph's place in the atlas.
#[derive(Debug, Clone, Copy)]
struct Entry {
    state: State,
    /// The raster's heap byte offset.
    location: u32,
    size: [u16; 2],
    bearing: [i16; 2],
    /// Window slots that show it.
    refs: u32,
}

/// What a slot assigned to a key shows, found under the atlas lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// Entry `id`'s raster: at `location` in the heap, `size` and
    /// `bearing` as [`GlyphRaster`]'s.
    Resident {
        id: u32,
        location: u32,
        size: [u16; 2],
        bearing: [i16; 2],
    },
    /// Not in the heap yet.
    Pending,
    /// Never placed: drawn as nothing.
    Unplaced,
}

/// A glyph key's hash: the four words mixed once. The map's hasher only
/// carries it.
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
    alloc: HeapAlloc,
    stats: AtlasStats,
}

impl AtlasState {
    /// What a slot assigned to `key` shows now.
    pub(crate) fn lookup(&self, key: GlyphKeyBits) -> Lookup {
        let Some(&id) = self.map.get(&MapKey(key)) else {
            return Lookup::Pending;
        };
        let entry = &self.entries[id as usize];
        match entry.state {
            State::Writing => Lookup::Pending,
            State::Unplaced(_) => Lookup::Unplaced,
            State::Resident => Lookup::Resident {
                id,
                location: entry.location,
                size: entry.size,
                bearing: entry.bearing,
            },
        }
    }

    /// A window slot shows entry `id` from now on.
    pub(crate) fn retain(&mut self, id: u32) {
        let entry = &mut self.entries[id as usize];
        entry.refs += 1;
        if entry.refs == 1 {
            self.stats.referenced += 1;
        }
    }

    /// A window slot that showed entry `id` no longer does.
    pub(crate) fn release(&mut self, id: u32) {
        let entry = &mut self.entries[id as usize];
        debug_assert!(entry.refs > 0, "a release without a retain");
        if entry.refs == 0 {
            return;
        }
        entry.refs -= 1;
        if entry.refs == 0 {
            self.stats.referenced -= 1;
        }
    }

    /// Entry `id`'s references. For tests.
    #[cfg(test)]
    pub(crate) fn refs(&self, id: u32) -> u32 {
        self.entries[id as usize].refs
    }

    /// Take a block for `key`'s raster and make its entry, being written:
    /// `Ok(None)` when it needs no write (an empty raster, resident at
    /// once) or the key is resident already, `Ok(Some((id, location)))`
    /// for a block to write, `Err` when it cannot be placed (counted once,
    /// its entry made unplaced) or, asked again, was not (the same `Err`).
    /// `lost`: the device is lost, so a new entry takes no block and is
    /// unplaced ([`GlyphUnplaced::Lost`]), whatever its size. The caller
    /// holds the writer lock, as every writer does from `begin` to
    /// `finish`: an entry still being written was left by a writer that
    /// panicked, and is made unplaced ([`GlyphUnplaced::Lost`]).
    #[cfg_attr(
        not(feature = "testing"),
        expect(
            dead_code,
            reason = "only the test fill writes rasters until the raster worker"
        )
    )]
    fn begin(
        &mut self,
        key: GlyphKeyBits,
        raster: &GlyphRaster<'_>,
        lost: bool,
    ) -> Result<Option<(u32, u32)>, GlyphUnplaced> {
        if let Some(&id) = self.map.get(&MapKey(key)) {
            let entry = &mut self.entries[id as usize];
            return match entry.state {
                State::Unplaced(reason) => Err(reason),
                State::Resident => Ok(None),
                State::Writing => {
                    entry.state = State::Unplaced(GlyphUnplaced::Lost);
                    self.stats.lost += 1;
                    Err(GlyphUnplaced::Lost)
                }
            };
        }
        let bytes = u32::from(raster.size[0]) * u32::from(raster.size[1]);
        let placed = if lost {
            self.stats.lost += 1;
            Err(GlyphUnplaced::Lost)
        } else if bytes == 0 {
            Ok(None)
        } else if !self.alloc.could_hold(bytes) {
            self.stats.too_large += 1;
            Err(GlyphUnplaced::TooLarge)
        } else {
            self.alloc.alloc(bytes).map(Some).ok_or_else(|| {
                self.stats.atlas_full += 1;
                GlyphUnplaced::AtlasFull
            })
        };
        let id = self.entries.len() as u32;
        let (state, location) = match placed {
            Ok(None) => (State::Resident, 0),
            Ok(Some(location)) => (State::Writing, location),
            Err(reason) => (State::Unplaced(reason), 0),
        };
        self.entries.push(Entry {
            state,
            location,
            size: raster.size,
            bearing: raster.bearing,
            refs: 0,
        });
        self.map.insert(MapKey(key), id);
        self.stats.entries += 1;
        self.stats.heap_used = u64::from(self.alloc.used());
        match state {
            State::Resident => self.stats.resident += 1,
            State::Writing | State::Unplaced(_) => {}
        }
        placed.map(|block| block.map(|location| (id, location)))
    }

    /// Entry `id`'s block was written (`written`), or its write failed.
    #[cfg_attr(
        not(feature = "testing"),
        expect(
            dead_code,
            reason = "only the test fill writes rasters until the raster worker"
        )
    )]
    fn finish(&mut self, id: u32, bytes: u64, written: bool) -> Result<(), GlyphUnplaced> {
        let entry = &mut self.entries[id as usize];
        debug_assert_eq!(entry.state, State::Writing);
        if written {
            entry.state = State::Resident;
            self.stats.resident += 1;
            self.stats.rasters += 1;
            self.stats.raster_bytes += bytes;
            Ok(())
        } else {
            entry.state = State::Unplaced(GlyphUnplaced::Lost);
            self.stats.lost += 1;
            Err(GlyphUnplaced::Lost)
        }
    }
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
    #[cfg_attr(
        not(feature = "testing"),
        expect(
            dead_code,
            reason = "only the test fill writes rasters until the raster worker"
        )
    )]
    const OPEN_BYTES: usize = 64 << 10;

    /// Write `bytes` at `offset` (a block's, 16-byte aligned): whether all
    /// of them went in. The degraded route pads the tail to a word with
    /// zeros (`scratch`), as `write_buffer` needs.
    #[cfg_attr(
        not(feature = "testing"),
        expect(
            dead_code,
            reason = "only the test fill writes rasters until the raster worker"
        )
    )]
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
    /// The heap's writer and the degraded route's scratch: only a writer
    /// takes it, never a frame thread.
    #[cfg_attr(
        not(feature = "testing"),
        expect(
            dead_code,
            reason = "only the test fill writes rasters until the raster worker"
        )
    )]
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
    /// A heap of `bytes` (rounded down to 16-byte units, within the
    /// device's storage-binding limit, at least one unit) on `route`.
    pub(crate) fn new(device: &wgpu::Device, route: UploadRoute, bytes: u64) -> Self {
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
        let reserved = reserved_entries(bytes);
        let mut map = HashMap::default();
        map.reserve(reserved);
        let alloc = HeapAlloc::new(bytes as u32);
        let state = AtlasState {
            map,
            entries: Vec::with_capacity(reserved),
            stats: AtlasStats {
                heap_bytes: u64::from(alloc.capacity()),
                ..AtlasStats::default()
            },
            alloc,
        };
        Self {
            heap,
            state: Mutex::new(state),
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

    fn lock(&self, waits: &mut LockWaits) -> MutexGuard<'_, AtlasState> {
        lock_counted(&self.state, waits)
    }

    /// The counters and gauges.
    pub(crate) fn stats(&self) -> AtlasStats {
        self.lock(&mut LockWaits::default()).stats
    }

    /// Put `raster` in the heap for `key`, unless the key has an entry
    /// already (then nothing is written: `Ok`, or the entry's `Err` when
    /// it was never placed). `lost`: the device's loss flag, read under
    /// the writer lock (so a writer that waited for another sees a loss
    /// that came meanwhile); on a lost device nothing is written and a new
    /// entry is unplaced ([`GlyphUnplaced::Lost`]), on either route. Under
    /// the writer lock, the block is taken under the state lock, written
    /// outside it, fenced, and marked resident under it again: when this
    /// returns `Ok`, the raster is resident.
    #[cfg(feature = "testing")]
    pub(crate) fn fill(
        &self,
        queue: &wgpu::Queue,
        lost: &std::sync::atomic::AtomicBool,
        key: GlyphKeyBits,
        raster: &GlyphRaster<'_>,
    ) -> Result<(), GlyphUnplaced> {
        use std::sync::atomic::{Ordering, fence};

        let mut waits = LockWaits::default();
        let bytes = usize::from(raster.size[0]) * usize::from(raster.size[1]);
        if raster.coverage.len() != bytes {
            self.lock(&mut waits).stats.malformed += 1;
            return Err(GlyphUnplaced::Malformed);
        }
        let mut writer = lock_counted(&self.writer, &mut waits);
        let gone = lost.load(Ordering::Acquire);
        let Some((id, location)) = self.lock(&mut waits).begin(key, raster, gone)? else {
            return Ok(());
        };
        let written = !lost.load(Ordering::Acquire) && {
            let (writer, scratch) = &mut *writer;
            writer.write(queue, u64::from(location), raster.coverage, scratch)
        };
        // Every byte of the raster is stored before the entry says it is
        // resident: a frame thread that finds it so (under the lock, taken
        // after this thread's unlock below) names the block in its slot
        // table, and its submission reads the block. On x86-64 this is an
        // `mfence`, which drains the write-combining buffers the mapped
        // heap's stores wait in; the lock's release orders it for the CPU.
        fence(Ordering::SeqCst);
        self.lock(&mut waits).finish(id, bytes as u64, written)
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
        AtlasState {
            map: HashMap::default(),
            entries: Vec::new(),
            alloc: HeapAlloc::new(bytes),
            stats: AtlasStats::default(),
        }
    }

    fn raster(size: [u16; 2]) -> GlyphRaster<'static> {
        GlyphRaster {
            size,
            bearing: [1, -9],
            coverage: &[],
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
        assert_eq!(state.lookup(a), Lookup::Pending, "no entry yet");
        let (id, location) = state
            .begin(a, &raster([4, 4]), false)
            .expect("room")
            .expect("a block to write");
        assert_eq!(location, 0);
        assert_eq!(state.lookup(a), Lookup::Pending, "being written");
        state.finish(id, 16, true).expect("written");
        assert_eq!(
            state.begin(a, &raster([4, 4]), false),
            Ok(None),
            "known: no write"
        );
        assert_eq!(
            state.lookup(a),
            Lookup::Resident {
                id,
                location: 0,
                size: [4, 4],
                bearing: [1, -9],
            }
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
        assert_eq!(state.lookup(big), Lookup::Unplaced);
        assert_eq!(state.lookup(late), Lookup::Unplaced);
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
            matches!(state.lookup(space), Lookup::Resident { size: [0, 12], .. }),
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
        assert_eq!(state.lookup(failed), Lookup::Unplaced);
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
        assert_eq!(state.lookup(a), Lookup::Unplaced);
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
            assert_eq!(state.lookup(fresh), Lookup::Unplaced);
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
        assert_eq!(reserved_entries(4 << 20), 8192);
        assert_eq!(reserved_entries(64 << 10), 1024, "at least 1,024");
        assert_eq!(reserved_entries(1 << 30), 65_536, "at most 65,536");
    }
}
