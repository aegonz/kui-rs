//! The engine's shaped-text cache ([`ShapeCache`]): its entries in one
//! `Vec`, its own hash table over them ([`ShapeTable`]), and a two-frame
//! clock that picks the entry a full cache drops: an entry neither this
//! frame nor the previous active frame used, then one only inserted last
//! frame, then one hit last frame, and in a crowded frame an O(1) drop.

use std::num::{NonZeroU16, NonZeroU32};
use std::sync::Arc;

use crate::face_table::next_cache_tag;
use crate::style::TextStyle;
use crate::text_key::{StyleKeyPrefix, WidthKey};
use crate::{ShapedText, TextKey};

/// Where a [`ShapeCache`] holds a shape: its entry's index. An entry keeps
/// its slot until the cache drops it to make room, so a lookup's slot is
/// read right away, before the cache next changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot(u32);

/// An opaque handle to a cached shape in one [`TextEngine`](crate::TextEngine):
/// a cache slot paired with its generation counter and a per-engine tag.
///
/// Retaining a `ShapeHandle` across measure and paint (or across frames) lets
/// [`TextEngine::shape_with_handle`](crate::TextEngine::shape_with_handle)
/// look up the cached [`ShapedText`] with no text hashing and no hash-table
/// probe: one metadata check (engine tag, slot bounds, generation, style,
/// scale, and width fit) plus one byte-slice equality check of the text,
/// falling back seamlessly to full lookup/shaping when the slot was evicted,
/// came from another engine, or any input changed.
///
/// Its order (`Ord`) means nothing about the shapes: it exists so a set
/// of handles can be sorted and its duplicates dropped (a pin set's close).
///
/// Its fields are private; `Option<ShapeHandle>` stays 8 bytes via the
/// generation's non-zero niche:
///
/// ```
/// assert_eq!(std::mem::size_of::<kui_text::ShapeHandle>(), 8);
/// assert_eq!(std::mem::size_of::<Option<kui_text::ShapeHandle>>(), 8);
/// ```
///
/// ```compile_fail,E0616
/// fn slot(handle: kui_text::ShapeHandle) -> u16 {
///     handle.slot
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn engine_tag(handle: kui_text::ShapeHandle) -> u16 {
///     handle.engine_tag
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn generation(handle: kui_text::ShapeHandle) -> std::num::NonZeroU32 {
///     handle.generation
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShapeHandle {
    /// Non-zero generation of the slot when this handle was issued; bumped on
    /// every write/eviction overwrite (wrapping safely past 0).
    generation: NonZeroU32,
    /// Index into `ShapeCache::entries` (`0..=65_534`).
    slot: u16,
    /// Per-cache tag distinguishing engines so cross-engine handles reject in
    /// one compare without inspecting cache entries.
    engine_tag: u16,
}

impl ShapeHandle {
    #[inline]
    const fn new(slot: u32, generation: NonZeroU32, engine_tag: u16) -> Self {
        debug_assert!(slot < u16::MAX as u32, "cache capacity is a u16");
        Self {
            generation,
            slot: slot as u16,
            engine_tag,
        }
    }
}

const _: () = assert!(size_of::<ShapeHandle>() == 8, "ShapeHandle is 8 bytes");
const _: () = assert!(
    size_of::<Option<ShapeHandle>>() == 8,
    "Option<ShapeHandle> uses the NonZeroU32 niche"
);

/// Advance a slot's generation counter, wrapping cleanly past `0`.
#[inline]
const fn next_generation(generation: NonZeroU32) -> NonZeroU32 {
    match NonZeroU32::new(generation.get().wrapping_add(1)) {
        Some(next) => next,
        None => NonZeroU32::MIN,
    }
}

/// Fast byte-slice equality that handles `0..=16` bytes inline (avoiding any
/// function call or dynamic `bcmp`/`memcmp` PLT stub on prices and short UI
/// labels, checking the tail word first so ticking digits like `"100.00"` vs
/// `"100.01"` reject on the very first load) and delegates longer slices to
/// [`bytes_eq_long`].
#[allow(clippy::inline_always)]
#[inline(always)]
fn bytes_eq_fast(a: &[u8], b: &[u8]) -> bool {
    let len = a.len();
    if len != b.len() {
        return false;
    }
    if len <= 16 {
        if len >= 8 {
            let tail = len - 8;
            let a_tail = u64::from_ne_bytes([
                a[tail],
                a[tail + 1],
                a[tail + 2],
                a[tail + 3],
                a[tail + 4],
                a[tail + 5],
                a[tail + 6],
                a[tail + 7],
            ]);
            let b_tail = u64::from_ne_bytes([
                b[tail],
                b[tail + 1],
                b[tail + 2],
                b[tail + 3],
                b[tail + 4],
                b[tail + 5],
                b[tail + 6],
                b[tail + 7],
            ]);
            if a_tail != b_tail {
                return false;
            }
            let a_head = u64::from_ne_bytes([a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]]);
            let b_head = u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            return a_head == b_head;
        }
        if len >= 4 {
            let tail = len - 4;
            let a_tail = u32::from_ne_bytes([a[tail], a[tail + 1], a[tail + 2], a[tail + 3]]);
            let b_tail = u32::from_ne_bytes([b[tail], b[tail + 1], b[tail + 2], b[tail + 3]]);
            if a_tail != b_tail {
                return false;
            }
            let a_head = u32::from_ne_bytes([a[0], a[1], a[2], a[3]]);
            let b_head = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
            return a_head == b_head;
        }
        if len == 0 {
            return true;
        }
        let mid = len >> 1;
        return a[len - 1] == b[len - 1] && a[0] == b[0] && a[mid] == b[mid];
    }
    bytes_eq_long(a, b)
}

/// Out-of-line byte-slice equality for equal-length slices longer than 16 bytes.
#[inline(never)]
fn bytes_eq_long(a: &[u8], b: &[u8]) -> bool {
    let len = a.len();
    a[len - 1] == b[len - 1] && a[0] == b[0] && a == b
}

struct CacheEntry {
    key: TextKey,
    /// The shaped string: the key holds only its hash, so every hit
    /// compares it.
    content: Box<str>,
    shaped: Arc<ShapedText>,
    /// Generation counter for this slot, bumped on every overwrite so stale
    /// [`ShapeHandle`]s reject in O(1).
    generation: NonZeroU32,
    /// Mirror of [`Bucket::fit`] for this entry so [`ShapeHandle`] hits check
    /// `Unbounded` width fit without touching [`ShapeTable`].
    fit: u16,
}

impl CacheEntry {
    /// Whether this `Unbounded` entry serves a request `px` pixels wide
    /// (identical to `Bucket::may_serve` + `FIT_ASK` exact check).
    #[inline]
    fn may_serve(&self, px: u32, style: &TextStyle) -> bool {
        let fit = self.fit;
        u32::from(fit) <= px.min(u32::from(Bucket::FIT_ASK))
            && (fit != Bucket::FIT_ASK || ShapeCache::check_fit_ask(&self.shaped, style, px))
    }
}

const _: () = assert!(size_of::<CacheEntry>() == 80, "CacheEntry is 80 bytes");

/// A [`ShapeTable`] bucket: its entry's index, and for an `Unbounded` entry
/// the narrowest whole width its shape fits ([`ShapedText::min_fit_px`]), so
/// a request at a width the shape does not fit passes the entry by without
/// reading it. Four bytes; emptiness lives in the parallel control byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bucket {
    /// The entry's index: the capacity is a `u16` (at most 65,535 entries,
    /// slots `0..=65_534`).
    slot: u16,
    /// The narrowest whole width, in device pixels, the entry's shape
    /// serves; [`Self::FIT_NONE`] for a keyed width's entry or a shape
    /// that fits no width, [`Self::FIT_ASK`] for one too wide to hold.
    fit: u16,
}

impl Bucket {
    /// Serves no width.
    const FIT_NONE: u16 = u16::MAX;
    /// Fits from 65,534 px or wider, past what a bucket holds exactly:
    /// a request from 65,534 px asks the shape ([`ShapedText::fits`]).
    const FIT_ASK: u16 = u16::MAX - 1;
    /// Zero-initialized placeholder for an empty slot (never read while the
    /// slot's control byte is [`ShapeTable::EMPTY`], so allocating the
    /// table uses zeroed pages).
    const ZERO: Self = Self { slot: 0, fit: 0 };

    /// The bucket for `shaped`, stored under `key` (in its shaping style:
    /// the fit reads only `max_lines` and `overflow`, which the scale
    /// leaves alone, so a request in the unscaled style reads the same).
    fn new(slot: u32, key: TextKey, shaped: &ShapedText, style: &TextStyle) -> Self {
        debug_assert!(slot < u32::from(u16::MAX), "the capacity is a u16");
        let fit = if key.width() == WidthKey::Unbounded {
            Self::fit_of(shaped.min_fit_px(style))
        } else {
            Self::FIT_NONE
        };
        Self {
            slot: slot as u16,
            fit,
        }
    }

    /// The fit a bucket holds for a shape that fits from `min_fit_px`.
    fn fit_of(min_fit_px: Option<u32>) -> u16 {
        min_fit_px.map_or(Self::FIT_NONE, |px| px.min(u32::from(Self::FIT_ASK)) as u16)
    }

    /// Whether the shape may serve a request `px` wide: certainly, from a
    /// fit below [`Self::FIT_ASK`]; the shape decides from `FIT_ASK` on;
    /// [`Self::FIT_NONE`] serves none. One compare per bucket, since
    /// `px.min(FIT_ASK)` is the same for every bucket a probe reads.
    #[inline]
    fn may_serve(self, px: u32) -> bool {
        u32::from(self.fit) <= px.min(u32::from(Self::FIT_ASK))
    }
}

const _: () = assert!(size_of::<Bucket>() == 4, "a bucket is one u32");

/// The low half of `key`'s hash ([`TextKey::lane_hash`]): its bucket's
/// tag. The key's fields were hashed once, when it was made: this only
/// mixes in the width lane.
#[inline]
const fn tag_of(key: &TextKey) -> u32 {
    key.lane_hash() as u32
}

/// Mask for the four tag bits carried in a [`ShapeTable`] control byte.
const TAG4_MASK: u8 = 0x0f;
/// Three-bit fit tier stored for [`Bucket::FIT_NONE`] (bounded keys and
/// shapes that fit no width).
const TIER_FIT_NONE: u8 = 7;

/// Coarse 16-px tier (`0..=7`) for a bucket's `fit`, packed into bits
/// `4..=6` of its control byte:
/// - `0..=5`: `fit >> 4` (`0..15, 16..31, 32..47, 48..63, 64..79, 80..95 px`)
/// - `6`: `>= 96 px` (including [`Bucket::FIT_ASK`])
/// - `7`: [`Bucket::FIT_NONE`] (serves no width)
///
/// Monotonic with `fit`, so any request `px` whose [`px_tier_of`] is below
/// this tier cannot be served by the bucket and skips reading `buckets`.
#[inline]
const fn fit_tier_of(fit: u16) -> u8 {
    if fit == Bucket::FIT_NONE {
        TIER_FIT_NONE
    } else {
        let tier = fit >> 4;
        if tier > 6 { 6 } else { tier as u8 }
    }
}

/// Coarse 16-px tier (`0..=6`) for a requested width `px`: whenever
/// `bucket.may_serve(px)` holds, `fit_tier_of(bucket.fit) <= px_tier_of(px)`.
/// Branchless (folds with `<< 4 | 0x8f` into a single `orr` + `csel`).
#[inline]
const fn px_tier_of(px: u32) -> u8 {
    let tier = px >> 4;
    if tier > 6 { 6 } else { tier as u8 }
}

/// The top four bits of `tag` (`tag >> 28`): disjoint from the home bits
/// (at most 18 low bits at the 65,535 capacity limit).
#[inline]
const fn tag4_of(tag: u32) -> u8 {
    (tag >> 28) as u8
}

/// A full bucket's control byte ([`ShapeTable`]): bit 7 set (never
/// [`ShapeTable::EMPTY`]), bits `4..=6` holding [`fit_tier_of`], and bits
/// `0..=3` holding [`tag4_of`].
#[inline]
const fn control_of(tag: u32, fit: u16) -> u8 {
    0x80 | (fit_tier_of(fit) << 4) | tag4_of(tag)
}

/// The cache's hash table: 4-byte [`Bucket`]s in one power-of-two array
/// (256 KB at 10,000 entries), made at its full size and never grown, and a
/// 1-byte control per bucket in a parallel array (64 KB at 10,000 entries:
/// [`Self::EMPTY`] or [`control_of`]). Total memory is 320 KB, matching
/// F-354's hashbrown table.
///
/// A key's run starts at its home bucket (the tag's low bits) and walks
/// linearly (wrapping past the end to the front) to the first
/// [`Self::EMPTY`] byte, which ends every probe.
///
/// - A miss ends on the 64 KB control array without reading `buckets` (~99 %
///   of misses at `<= 16 %` load).
/// - A bounded request probing the `Unbounded` lane (`find_serving`) checks
///   the control byte's 3-bit `fit_tier` against the request's width tier,
///   rejecting wrapping and truncated labels without reading `buckets`.
/// - A bounded request probing its own lane (`find_bounded`) compares the
///   whole control byte (`0xf0 | tag4`), since every bounded entry has
///   `FIT_NONE` (`tier == 7`).
/// - A removal closes its hole by backward-shift deletion (tombstone-free,
///   so the table never rehashes). When the slot right after `home` is
///   empty (~85 % of evictions), `remove` clears `controls[home]` directly
///   with one byte read and one byte write, touching no bucket and no entry.
///   Otherwise `place_of` locates the victim from `controls` alone when one
///   byte matches its tag, and `remove` shifts later buckets back (leaving
///   the final hole's bucket payload untouched — `controls[hole] == EMPTY`
///   is the sole emptiness marker).
struct ShapeTable {
    /// Per bucket, [`Self::EMPTY`] or [`control_of`] its tag and fit.
    controls: Box<[u8]>,
    /// Parallel 4-byte buckets; slots whose control is [`Self::EMPTY`] are
    /// never read.
    buckets: Box<[Bucket]>,
}

impl ShapeTable {
    /// An empty bucket's control byte.
    const EMPTY: u8 = 0;

    /// An empty table of `buckets` buckets, a power of two.
    fn new(buckets: usize) -> Self {
        assert!(buckets.is_power_of_two(), "{buckets} buckets");
        Self {
            controls: vec![Self::EMPTY; buckets].into_boxed_slice(),
            buckets: vec![Bucket::ZERO; buckets].into_boxed_slice(),
        }
    }

    #[inline]
    fn mask(&self) -> usize {
        self.controls.len() - 1
    }

    #[inline]
    fn is_empty_at(&self, at: usize) -> bool {
        self.controls[at] == Self::EMPTY
    }

    #[inline]
    fn write_at(&mut self, at: usize, tag: u32, bucket: Bucket) {
        self.controls[at] = control_of(tag, bucket.fit);
        self.buckets[at] = bucket;
    }

    /// Walk `tag`'s linear run from its home bucket to the first [`Self::EMPTY`]
    /// control byte, returning the first `(index, bucket)` whose control byte
    /// satisfies `ctrl_ok` and whose bucket satisfies `is`.
    #[inline]
    fn probe(
        &self,
        tag: u32,
        mut ctrl_ok: impl FnMut(u8) -> bool,
        mut is: impl FnMut(Bucket) -> bool,
    ) -> Option<(usize, Bucket)> {
        if self.controls.len() != self.buckets.len() {
            unreachable!();
        }
        let mask = self.mask();
        let mut at = tag as usize & mask;
        loop {
            let byte = self.controls[at];
            if byte == Self::EMPTY {
                return None;
            }
            if ctrl_ok(byte) {
                let bucket = self.buckets[at];
                if is(bucket) {
                    return Some((at, bucket));
                }
            }
            at = (at + 1) & mask;
        }
    }

    /// The first bucket in `tag`'s run whose control byte carries `tag4`
    /// and that `is` accepts.
    #[inline]
    fn find(&self, tag: u32, is: impl FnMut(Bucket) -> bool) -> Option<Bucket> {
        let tag4 = tag4_of(tag);
        self.probe(tag, |byte| (byte & TAG4_MASK) == tag4, is)
            .map(|(_, bucket)| bucket)
    }

    /// Bounded own-key probe: every bounded entry holds `Bucket::FIT_NONE`
    /// (`TIER_FIT_NONE`), so an exact byte compare rejects all `Unbounded`
    /// fitting entries without masking or reading `buckets`.
    #[inline]
    fn find_bounded(&self, tag: u32, is: impl FnMut(Bucket) -> bool) -> Option<Bucket> {
        let exact = 0x80 | (TIER_FIT_NONE << 4) | tag4_of(tag);
        self.probe(tag, |byte| byte == exact, is)
            .map(|(_, bucket)| bucket)
    }

    /// Bounded probe on the `Unbounded` lane: skips reading `buckets[at]`
    /// whenever the control byte's `fit_tier` exceeds `px_tier_of(px)`.
    #[inline]
    fn find_serving(&self, tag: u32, px: u32, is: impl FnMut(Bucket) -> bool) -> Option<Bucket> {
        let tag4 = tag4_of(tag);
        // Any occupied byte `0x80 | (tier << 4) | t4` with `t4 == tag4`
        // satisfies `byte <= max_ctrl` iff `tier <= px_tier_of(px)`.
        let max_ctrl = 0x80 | (px_tier_of(px) << 4) | TAG4_MASK;
        self.probe(
            tag,
            |byte| byte <= max_ctrl && (byte & TAG4_MASK) == tag4,
            is,
        )
        .map(|(_, bucket)| bucket)
    }

    /// Index of the first bucket in `tag`'s run whose control byte carries
    /// `tag4` and that `is` accepts.
    #[inline]
    fn position(&self, tag: u32, is: impl FnMut(Bucket) -> bool) -> Option<usize> {
        let tag4 = tag4_of(tag);
        self.probe(tag, |byte| (byte & TAG4_MASK) == tag4, is)
            .map(|(at, _)| at)
    }

    /// Put `bucket` (with hash tag `tag`) at the end of its run. Its key is
    /// not held already.
    fn insert(&mut self, tag: u32, bucket: Bucket) {
        let mask = self.mask();
        let mut at = tag as usize & mask;
        while self.controls[at] != Self::EMPTY {
            at = (at + 1) & mask;
        }
        self.write_at(at, tag, bucket);
    }

    /// Take out entry `slot`'s bucket, whose tag is `tag`, and close the
    /// hole by backward shift. Leaves the final hole's bucket payload
    /// untouched (`controls[hole] = EMPTY` is the emptiness sentinel).
    fn remove(&mut self, tag: u32, slot: u16, mut home_of: impl FnMut(u16) -> usize) {
        let mask = self.mask();
        let base = tag as usize & mask;
        // Fast path (~73 % of evictions): if the slot right after `base` is
        // empty, the run has length 1, so `slot` sits at `base` and nothing
        // follows it to shift back — zero bucket or entry reads/writes.
        if self.controls[(base + 1) & mask] == Self::EMPTY {
            debug_assert!(
                self.controls[base] != Self::EMPTY && self.buckets[base].slot == slot,
                "singleton run holds the evicted slot at its home"
            );
            self.controls[base] = Self::EMPTY;
            return;
        }
        let mut hole = self.place_of(tag, slot);
        let mut at = hole;
        loop {
            at = (at + 1) & mask;
            let control = self.controls[at];
            if control == Self::EMPTY {
                break;
            }
            let bucket = self.buckets[at];
            let start = home_of(bucket.slot);
            // Its distance from its home, against the hole's distance back.
            if at.wrapping_sub(start) & mask >= at.wrapping_sub(hole) & mask {
                self.controls[hole] = control;
                self.buckets[hole] = bucket;
                hole = at;
            }
        }
        self.controls[hole] = Self::EMPTY;
    }

    /// Where entry `slot`'s bucket, whose tag is `tag`, sits. Its run holds
    /// it, so when one control byte in the run carries `tag4`, that byte
    /// marks its bucket and no bucket is read; otherwise matching buckets
    /// are checked for `slot`.
    fn place_of(&self, tag: u32, slot: u16) -> usize {
        let mask = self.mask();
        let tag4 = tag4_of(tag);
        let (mut at, mut first, mut matches) = (tag as usize & mask, 0, 0_u32);
        loop {
            let byte = self.controls[at];
            if byte == Self::EMPTY {
                break;
            }
            if (byte & TAG4_MASK) == tag4 {
                if matches == 0 {
                    first = at;
                }
                matches += 1;
            }
            at = (at + 1) & mask;
        }
        if matches == 1 {
            debug_assert_eq!(self.buckets[first].slot, slot, "the run's only tag4 byte");
            return first;
        }
        self.position(tag, |bucket| bucket.slot == slot)
            .expect("every entry is in the table")
    }

    /// The full buckets, after checking every run: from its home to where
    /// it sits, no bucket is empty, so a probe from its home finds it; and
    /// each control byte agrees with `control_of(tag, bucket.fit)`.
    #[cfg(test)]
    fn check(&self, tag_of_slot: impl Fn(u16) -> u32) -> usize {
        let mask = self.mask();
        let mut full = 0;
        assert_eq!(self.controls.len(), self.buckets.len(), "a byte a bucket");
        for (at, (&control, &bucket)) in self.controls.iter().zip(&*self.buckets).enumerate() {
            if control == Self::EMPTY {
                continue;
            }
            let tag = tag_of_slot(bucket.slot);
            assert_eq!(
                control,
                control_of(tag, bucket.fit),
                "bucket {at}'s control byte"
            );
            full += 1;
            let mut on = tag as usize & mask;
            while on != at {
                assert_ne!(
                    self.controls[on],
                    Self::EMPTY,
                    "bucket {at} (home {}) is past a gap at {on}",
                    tag as usize & mask
                );
                on = (on + 1) & mask;
            }
        }
        assert!(
            full < self.buckets.len(),
            "an empty bucket ends every probe"
        );
        full
    }
}

/// Buckets per entry of capacity, at least ([`ShapeCache::new`]): 65,536
/// buckets (256 KB of 4-byte buckets + 64 KB of control bytes = 320 KB) at
/// the engine's 10,000-entry capacity, and 262,144 buckets (1.25 MB) at the
/// 65,535 limit.
const TABLE_ROOM: usize = 4;

/// The underline a cut list was made for: its band of device rows below
/// the baseline row and its pad, in device pixels. A shape's key is in
/// device pixels, so styles of other sizes at other scales can share a
/// shape, and their strokes cut it at other rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CutsFor {
    pub(crate) band: [f32; 2],
    pub(crate) pad: f32,
}

/// A slot's kept underline pieces: the generation of the shape and the
/// stroke they were made for, and the list.
type KeptCuts = (NonZeroU32, CutsFor, Box<[[f32; 2]]>);
const _: () = assert!(
    size_of::<Option<KeptCuts>>() == 32,
    "a slot's kept cuts are 32 bytes"
);

/// The engine's shaped-text cache, under [`TextKey`]s, with no lock and no
/// atomic, since only its engine reaches it.
///
/// The entries sit in one `Vec`, and the cache's own table maps each key
/// to its entry's index ([`ShapeTable`]). A lookup returns that index
/// ([`Slot`]), so a hit probes the table once per lane it reads: once
/// with no width, twice at most with one (the `Unbounded` lane, then the
/// key's own). The `Unbounded` probe rejects non-fitting entries directly
/// from the control byte's fit tier or the bucket's exact fit before
/// reading the entry.
///
/// A full cache drops entries by a two-frame, 62-frame-window age clock:
/// each entry keeps a byte stamping the frame it was last touched in, with
/// bit 0 distinguishing a cache hit (odd, `frame | 1`) from an insert (even,
/// `frame`). A second hit in the same frame sees `*used == frame | 1` and
/// writes nothing. [`Self::begin_frame`] advances the frame lazily (only
/// when the prior frame touched the cache, so non-text frames neither lose
/// retained recency nor run a wrap remap). On wrap past [`Self::LAST_FRAME`]
/// (`250`: after the first 126 active frames, then every 64 active frames),
/// stamps in `128..=251` (the most recent 62 active frames) shift down by
/// `128` to `0..=123` preserving chronological order and bit 0, while older
/// stamps remap to [`Self::OLD_INS`] (`254`) or [`Self::OLD_HIT`] (`255`).
///
/// To make room, exact O(1) counters pick the lowest non-empty eviction tier:
/// 1. Stale insert-only (`stale_ins > 0`: even stamps older than `prev_frame`
///    and [`Self::OLD_INS`]): drops dead one-shot inserts ahead of periodic
///    hit panels (e.g. rotating sets or 10 Hz panels on a 120 Hz display).
/// 2. Stale hit (`stale_hit > 0`: odd stamps older than `prev_frame` and
///    [`Self::OLD_HIT`]): prefers the oldest stale stamp (`OLD_HIT` first,
///    then smallest odd stamp, cached in `stale_floor` so entries from the
///    same old frame evict in SWAR scans without rescanning), matching
///    frame-granularity LRU for periods up to 62 active frames (entries
///    untouched for `>= 63` active frames share [`Self::OLD_HIT`]).
/// 3. Previous-frame insert-only (`prev_ins > 0`, never hit since): keeps
///    hot labels alive even when misses run before hot texts in a frame.
/// 4. Previous-frame hit (`prev_hit > 0`, not yet used this frame).
/// 5. Crowded: every slot was hit or inserted this frame (`crowded_frames`
///    increments once per frame). Evicts in O(1) without scanning,
///    preferring an insert-only slot (`hand` or `last_inserted`) over a
///    hit slot before falling back to `hand`.
///
/// The table is made at its full size and never rehashes (`ShapeTable`).
/// An insert allocates nothing but the entry's text, and an entry keeps
/// its slot for as long as it is held.
pub(crate) struct ShapeCache {
    table: ShapeTable,
    entries: Vec<CacheEntry>,
    /// Entries held at most: `entries` never grows past it.
    capacity: usize,
    /// Per slot, the frame stamp (`frame` = inserted, `frame | 1` = hit,
    /// [`Self::OLD_INS`], or [`Self::OLD_HIT`]). Padded to whole 8-byte words
    /// so the hand scans eight slots per word; slots past `capacity` are
    /// masked off.
    used: Box<[u8]>,
    /// The current frame (even, `0..=LAST_FRAME`).
    frame: u8,
    /// The previous active frame (even, `0..=LAST_FRAME`, or
    /// [`Self::NO_PREV`] before the first active frame ends).
    prev_frame: u8,
    /// Oldest stale-hit stamp currently targeted by Tier 2 (`OLD_HIT` or an
    /// odd frame stamp); monotonically non-decreasing between wraps.
    stale_floor: u8,
    /// Whether this frame has recorded any hit or insert since the last
    /// [`Self::begin_frame`]: idle frames skip advancing `frame`.
    touched: bool,
    /// Whether this frame already filled every slot (`this_ins + this_hit
    /// == capacity`) and counted itself in [`Self::crowded_frames`].
    crowded: bool,
    /// Per-cache tag embedded in every issued [`ShapeHandle`] so cross-engine
    /// handles reject in one compare without touching `entries`.
    engine_tag: u16,
    /// The next slot the hand looks at.
    hand: u32,
    /// The slot most recently populated by `insert` (or `NO_SLOT`), checked
    /// in O(1) when crowded so repeat misses do not evict hit entries.
    last_inserted: u32,
    /// Exact counts of slots in `0..entries.len()` holding each stamp class
    /// (six pairwise-disjoint buckets summing to `entries.len()`).
    this_ins: u32,
    this_hit: u32,
    prev_ins: u32,
    prev_hit: u32,
    stale_ins: u32,
    stale_hit: u32,
    /// Each slot's underline pieces ([`crate::UnderlinePieces`]: its runs'
    /// extents less their ink cuts), with the generation of the shape and
    /// the stroke ([`CutsFor`]) they were made for, from the slot's first
    /// underlined paint, and cleared with the slot's shape. Empty until
    /// the cache's first underlined paint, then filled up to the last slot
    /// that has had one (32 bytes a slot, at most 320 KB at the engine's
    /// 10,000). Its room doubles as a `Vec`'s does but never past the
    /// cache's slots, and grows only in a call that is making a cut list,
    /// which allocates anyway: a warm frame, which makes none, never grows
    /// it.
    cuts: Vec<Option<KeptCuts>>,
    /// Each slot's pin count, the holders keeping its shape from being
    /// dropped ([`Self::pin`]): empty until the first pin, then one `u16`
    /// a slot (20 KB at the engine's 10,000). Only [`Self::victim`] and
    /// the pin calls read it.
    pins: Vec<u16>,
    /// The slots whose count is not zero, each once: the distinct pinned
    /// slots, at most [`Self::pin_cap`].
    pinned: Vec<u16>,
    /// Each pinned slot's place in [`Self::pinned`] (allocated with
    /// [`Self::pins`]), so a release to zero takes it out in O(1).
    pin_at: Vec<u16>,
    /// A rescue ran this frame ([`Self::victim_past_pins`]).
    rescued: bool,
    /// Pins refused: past [`Self::pin_cap`] distinct slots, or a full count.
    pins_refused: u64,
    /// Shapes the cache dropped to make room ([`crate::TextEngine::evictions`]).
    evictions: u64,
    /// Frames whose texts outnumbered the cache ([`Self::crowded_frames`]).
    crowded_frames: u64,
    /// Test-only counter of validated [`ShapeHandle`] fast-path hits
    /// ([`Self::get_validated`]). Compiled out of production release builds.
    #[cfg(any(test, feature = "counters"))]
    handle_hits: u64,
    /// Test-only counter of hash-table probes in [`Self::find`]. Compiled out
    /// of production release builds.
    #[cfg(any(test, feature = "counters"))]
    table_probes: std::cell::Cell<u64>,
    /// Test-only counter of 8-byte word steps taken by victim scans.
    #[cfg(test)]
    scan_word_steps: std::cell::Cell<u64>,
    /// Test-only counts of [`Self::victim_past_pins`]'s rescues and the
    /// pinned slots they marked hit.
    #[cfg(test)]
    rescues: (u64, u64),
}

impl ShapeCache {
    /// Last valid even frame before wrapping (`0, 2, ..., 250`; wraps shift
    /// `128..=251` down to `0..=123` and resume at `124`).
    const LAST_FRAME: u8 = 250;
    /// Shift subtracted from recent stamps (`>= WRAP_SHIFT`) on wrap,
    /// retaining 62 active frames of chronological history across every wrap.
    const WRAP_SHIFT: u8 = 128;
    /// `prev_frame` before the first active frame ends: even, distinct from
    /// every valid frame and from [`Self::OLD_INS`], never stored in `used`.
    const NO_PREV: u8 = 252;
    /// Aged-out insert-only stamp: even, distinct from every valid frame
    /// (`0..=250`) and from [`Self::NO_PREV`] (`252`).
    const OLD_INS: u8 = 254;
    /// Aged-out hit stamp: odd, strictly older than every live hit stamp
    /// (`1..=251`).
    const OLD_HIT: u8 = 255;
    /// Sentinel for [`Self::last_inserted`] when no entry has been inserted.
    const NO_SLOT: u32 = u32::MAX;

    /// A cache of at most `capacity` entries, with its table of four
    /// buckets or more per entry, a power of two: 65,536 buckets (256 KB
    /// of buckets and 64 KB of control bytes = 320 KB) for 10,000 entries.
    ///
    /// The capacity is a `u16`, so at most 65,535 entries: slots run `0` to
    /// `65,534`, and a cache at that limit fills and drops entries as any
    /// other, with 262,144 buckets (1.25 MB). More would need a wider bucket.
    pub(crate) fn new(capacity: NonZeroU16) -> Self {
        let capacity = usize::from(capacity.get());
        Self {
            table: ShapeTable::new((capacity * TABLE_ROOM).next_power_of_two()),
            entries: Vec::new(),
            capacity,
            used: vec![Self::OLD_INS; capacity.div_ceil(8) * 8].into_boxed_slice(),
            frame: 0,
            prev_frame: Self::NO_PREV,
            stale_floor: Self::OLD_HIT,
            touched: false,
            crowded: false,
            engine_tag: next_cache_tag(),
            hand: 0,
            last_inserted: Self::NO_SLOT,
            this_ins: 0,
            this_hit: 0,
            prev_ins: 0,
            prev_hit: 0,
            stale_ins: 0,
            stale_hit: 0,
            cuts: Vec::new(),
            pins: Vec::new(),
            pinned: Vec::new(),
            pin_at: Vec::new(),
            rescued: false,
            pins_refused: 0,
            evictions: 0,
            crowded_frames: 0,
            #[cfg(any(test, feature = "counters"))]
            handle_hits: 0,
            #[cfg(any(test, feature = "counters"))]
            table_probes: std::cell::Cell::new(0),
            #[cfg(test)]
            scan_word_steps: std::cell::Cell::new(0),
            #[cfg(test)]
            rescues: (0, 0),
        }
    }

    /// Validated [`ShapeHandle`] hits served by [`Self::get_validated`].
    #[cfg(any(test, feature = "counters"))]
    pub(crate) const fn handle_hits(&self) -> u64 {
        self.handle_hits
    }

    /// Hash-table probes executed by [`Self::find`].
    #[cfg(any(test, feature = "counters"))]
    pub(crate) fn table_probes(&self) -> u64 {
        self.table_probes.get()
    }

    /// Shapes the cache dropped to make room.
    pub(crate) const fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Frames whose texts outnumbered the cache: every slot was already hit
    /// or inserted during the frame when another miss arrived.
    pub(crate) const fn crowded_frames(&self) -> u64 {
        self.crowded_frames
    }

    /// Start the next frame. Frames that performed no lookup or insert leave
    /// the frame clock untouched so retained widgets keep their recency and
    /// non-text frames pay zero array work. On wrap past
    /// [`Self::LAST_FRAME`] (after 126 active frames, then every 64 active
    /// frames), stamps in `128..=251` shift down by `128` (preserving 62
    /// frames of chronological order and hit/insert parity) and older stamps
    /// remap to [`Self::OLD_INS`] or [`Self::OLD_HIT`].
    pub(crate) fn begin_frame(&mut self) {
        self.crowded = false;
        self.rescued = false;
        if !self.touched {
            return;
        }
        self.touched = false;
        self.stale_ins += self.prev_ins;
        self.stale_hit += self.prev_hit;
        self.prev_ins = self.this_ins;
        self.prev_hit = self.this_hit;
        self.this_ins = 0;
        self.this_hit = 0;
        if self.frame == Self::LAST_FRAME {
            for byte in &mut self.used[..self.entries.len()] {
                let b = *byte;
                *byte = if (Self::WRAP_SHIFT..Self::NO_PREV).contains(&b) {
                    b - Self::WRAP_SHIFT
                } else if (b & 1) == 0 {
                    Self::OLD_INS
                } else {
                    Self::OLD_HIT
                };
            }
            self.prev_frame = Self::LAST_FRAME - Self::WRAP_SHIFT;
            self.frame = self.prev_frame + 2;
            self.stale_floor = Self::OLD_HIT;
        } else {
            self.prev_frame = self.frame;
            self.frame += 2;
        }
    }

    /// Exact fit check for shapes >= 65,534 px wide (`Bucket::FIT_ASK`).
    /// Kept cold and out of line so `style` fields do not stay live across
    /// the hot `Unbounded` probe loop.
    #[cold]
    #[inline(never)]
    fn check_fit_ask(shaped: &ShapedText, style: &TextStyle, px: u32) -> bool {
        shaped.fits(style, Some(px as f32))
    }

    /// Cold fallback for the rare case where the `Unbounded` probe matched
    /// `key` (either a `FIT_ASK` shape that did not fit `px` or a 64-bit
    /// text-hash collision) and needs to try `key`'s own bounded lane.
    /// Keeping this out of line ensures table pointers stay dead before
    /// `content` comparison on the hot `fits` path.
    #[cold]
    #[inline(never)]
    fn find_bounded_cold(&self, key: TextKey, content: &str) -> Option<Slot> {
        let entries = &self.entries;
        let bucket = self.table.find_bounded(tag_of(&key), |bucket| {
            entries[usize::from(bucket.slot)].key == key
        })?;
        let slot = usize::from(bucket.slot);
        (&*entries[slot].content == content).then_some(Slot(slot as u32))
    }

    /// The entry under an `Unbounded` `key`, by key alone. Kept out of line
    /// as a leaf function so the `no width` hit path keeps a small register
    /// frame.
    #[inline(never)]
    fn slot_of_unbounded(&self, key: TextKey) -> Option<u32> {
        let entries = &self.entries;
        self.table
            .find(tag_of(&key), |bucket| {
                entries[usize::from(bucket.slot)].key == key
            })
            .map(|bucket| u32::from(bucket.slot))
    }

    /// The entry under `key`, by key alone.
    #[cfg(test)]
    pub(crate) fn slot_of(&self, key: TextKey) -> Option<u32> {
        let entries = &self.entries;
        let bucket = match key.width() {
            WidthKey::Px(_) => self.table.find_bounded(tag_of(&key), |bucket| {
                entries[usize::from(bucket.slot)].key == key
            }),
            WidthKey::Unbounded => self.table.find(tag_of(&key), |bucket| {
                entries[usize::from(bucket.slot)].key == key
            }),
        };
        bucket.map(|bucket| u32::from(bucket.slot))
    }

    /// Where the shape for `key` is held, if it is: first the `Unbounded`
    /// entry, when it is exactly the shape `key`'s width would produce
    /// ([`ShapedText::fits`]), then `key` itself.
    ///
    /// The fit is checked in the control byte's coarse 16-px fit tier first,
    /// then on the bucket's exact fit before the entry is read: a request
    /// whose width the unbounded shape does not fit skips reading the bucket
    /// array on the `Unbounded` probe whenever its tier is below the shape's,
    /// and falls straight into `find_bounded` with the same table pointers.
    pub(crate) fn find(&self, key: TextKey, content: &str, style: &TextStyle) -> Option<Slot> {
        #[cfg(any(test, feature = "counters"))]
        self.table_probes
            .set(self.table_probes.get().wrapping_add(1));
        let WidthKey::Px(px) = key.width() else {
            let slot = self.slot_of_unbounded(key)?;
            return bytes_eq_fast(
                self.entries[slot as usize].content.as_bytes(),
                content.as_bytes(),
            )
            .then_some(Slot(slot));
        };
        let unbounded = key.with_width(WidthKey::Unbounded);
        let entries = &self.entries;
        if let Some(bucket) = self.table.find_serving(tag_of(&unbounded), px, |bucket| {
            bucket.may_serve(px) && entries[usize::from(bucket.slot)].key == unbounded
        }) {
            let slot = u32::from(bucket.slot);
            let entry = &entries[slot as usize];
            if (bucket.fit != Bucket::FIT_ASK || Self::check_fit_ask(&entry.shaped, style, px))
                && bytes_eq_fast(entry.content.as_bytes(), content.as_bytes())
            {
                return Some(Slot(slot));
            }
            return self.find_bounded_cold(key, content);
        }
        let slot = u32::from(
            self.table
                .find_bounded(tag_of(&key), |bucket| {
                    entries[usize::from(bucket.slot)].key == key
                })?
                .slot,
        );
        bytes_eq_fast(
            entries[slot as usize].content.as_bytes(),
            content.as_bytes(),
        )
        .then_some(Slot(slot))
    }

    /// The shape in `slot`, its entry marked hit this frame.
    pub(crate) fn get(&mut self, slot: Slot) -> &Arc<ShapedText> {
        self.visit(slot.0);
        self.shaped(slot)
    }

    /// The shape in `slot`, its entry's frame stamp left as it is: an
    /// insert's entry starts stamped as inserted (not hit) this frame.
    pub(crate) fn shaped(&self, slot: Slot) -> &Arc<ShapedText> {
        &self.entries[slot.0 as usize].shaped
    }

    /// Mark `slot` hit this frame without returning its shape.
    #[inline]
    pub(crate) fn touch(&mut self, slot: Slot) {
        self.visit(slot.0);
    }

    /// Whether underline pieces are kept for the shape in `slot` and the
    /// stroke `made`: not before its first underlined paint, nor when the
    /// pieces kept were made for another stroke.
    #[inline]
    pub(crate) fn has_cuts(&self, slot: Slot, made: CutsFor) -> bool {
        let at = slot.0 as usize;
        matches!(
            self.cuts.get(at),
            Some(Some((generation, kept, _)))
                if *generation == self.entries[at].generation && *kept == made
        )
    }

    /// The underline pieces kept for the shape in `slot`, which
    /// [`Self::has_cuts`] or [`Self::set_cuts`] has just vouched for (no
    /// generation or stroke check; empty where none are kept).
    #[inline]
    pub(crate) fn kept_cuts(&self, slot: Slot) -> &[[f32; 2]] {
        match self.cuts.get(slot.0 as usize) {
            Some(Some((_, _, list))) => list,
            _ => &[],
        }
    }

    /// The live slot `handle` names, by its engine tag, slot and
    /// generation alone: no key, style or text compare. For a handle the
    /// cache has just returned for the shape the caller asked for.
    #[inline]
    pub(crate) fn live_slot(&self, handle: ShapeHandle) -> Option<Slot> {
        let at = usize::from(handle.slot);
        (handle.engine_tag == self.engine_tag
            && self.entries.get(at)?.generation == handle.generation)
            .then_some(Slot(u32::from(handle.slot)))
    }

    /// Keep `list` as the underline pieces of the shape in `slot` for the
    /// stroke `made`, until the slot takes another shape or another stroke
    /// asks.
    pub(crate) fn set_cuts(&mut self, slot: Slot, made: CutsFor, list: Box<[[f32; 2]]>) {
        let at = slot.0 as usize;
        let len = self.cuts.len();
        if len <= at {
            // Doubling as a `Vec` does, but never past the cache's slots.
            let room = (2 * len).min(self.capacity).max(at + 1);
            self.cuts.reserve_exact(room - len);
            self.cuts.resize_with(at + 1, || None);
        }
        self.cuts[at] = Some((self.entries[at].generation, made, list));
    }

    /// The room kept for underline cuts, in slots.
    #[cfg(test)]
    pub(crate) fn cuts_room(&self) -> usize {
        self.cuts.capacity()
    }

    /// Drop the pieces of the shape `slot` held, which another replaces.
    #[inline]
    fn drop_cuts(&mut self, slot: u32) {
        if let Some(held) = self.cuts.get_mut(slot as usize) {
            *held = None;
        }
    }

    /// Build the [`ShapeHandle`] and borrow the [`Arc<ShapedText>`] for `slot`
    /// without altering its frame stamp.
    #[inline]
    pub(crate) fn handle_and_shaped(&self, slot: Slot) -> (ShapeHandle, &Arc<ShapedText>) {
        let entry = &self.entries[slot.0 as usize];
        (
            ShapeHandle::new(slot.0, entry.generation, self.engine_tag),
            &entry.shaped,
        )
    }

    /// Validate `handle` with no text hashing and no hash-table probe: one
    /// metadata check (engine tag, slot bounds, generation, style/scale
    /// `prefix`, and requested width lane `req_width`) plus one byte-slice
    /// equality check of `content`.
    #[inline]
    pub(crate) fn matches_handle(
        &self,
        handle: ShapeHandle,
        prefix: &StyleKeyPrefix,
        req_width: WidthKey,
        content: &str,
        style: &TextStyle,
    ) -> bool {
        if handle.engine_tag != self.engine_tag {
            return false;
        }
        let Some(entry) = self.entries.get(usize::from(handle.slot)) else {
            return false;
        };
        if entry.generation != handle.generation {
            return false;
        }
        // Check content bytes before style prefix and width fit so ticking
        // labels whose text changed exit in a single word compare without
        // touching style words or `may_serve`.
        if !bytes_eq_fast(entry.content.as_bytes(), content.as_bytes()) {
            return false;
        }
        let content_len = u32::try_from(content.len()).unwrap_or(u32::MAX);
        if !entry.key.matches_prefix(prefix, content_len) {
            return false;
        }
        match req_width {
            WidthKey::Unbounded => entry.key.width() == WidthKey::Unbounded,
            // A fitting single line, the common case, is held under
            // `Unbounded` and passes on its fit alone: only an `Unbounded`
            // entry has a fit (`Bucket::new` gives every other `FIT_NONE`,
            // which serves no width), so the width compare is left for a
            // shape held at its own width, a cut.
            WidthKey::Px(px) => entry.may_serve(px, style) || entry.key.width() == WidthKey::Px(px),
        }
    }

    /// Return the shape for a `handle` just validated by [`Self::matches_handle`],
    /// marking its slot hit in the frame clock.
    #[inline]
    pub(crate) fn get_validated(&mut self, handle: ShapeHandle) -> &Arc<ShapedText> {
        #[cfg(any(test, feature = "counters"))]
        {
            self.handle_hits = self.handle_hits.wrapping_add(1);
        }
        let slot = usize::from(handle.slot);
        self.visit(u32::from(handle.slot));
        &self.entries[slot].shaped
    }

    /// Look up `handle` by `(engine_tag, slot, generation)` alone in O(1),
    /// marking the slot hit in the frame clock on a match and returning `None`
    /// if the handle came from another cache or was evicted/overwritten.
    #[cfg(test)]
    #[inline]
    pub(crate) fn resolve_handle(&mut self, handle: ShapeHandle) -> Option<&Arc<ShapedText>> {
        if handle.engine_tag != self.engine_tag {
            return None;
        }
        let slot = usize::from(handle.slot);
        let live = self
            .entries
            .get(slot)
            .is_some_and(|entry| entry.generation == handle.generation);
        if !live {
            return None;
        }
        self.visit(u32::from(handle.slot));
        Some(&self.entries[slot].shaped)
    }

    /// Mark `slot` hit this frame, writing nothing when it already was.
    #[inline]
    fn visit(&mut self, slot: u32) {
        let hit = self.frame | 1;
        if self.used[slot as usize] != hit {
            self.mark_hit(slot);
        }
    }

    /// Decrement the exact class counter for a previously-held slot's `prev`
    /// stamp.
    #[inline]
    fn dec_stamp_count(&mut self, prev: u8) {
        if prev == self.frame {
            self.this_ins -= 1;
        } else if prev == self.frame | 1 {
            self.this_hit -= 1;
        } else if prev == self.prev_frame {
            self.prev_ins -= 1;
        } else if prev == self.prev_frame | 1 {
            self.prev_hit -= 1;
        } else if (prev & 1) == 0 {
            self.stale_ins -= 1;
        } else {
            self.stale_hit -= 1;
        }
    }

    /// Update `slot`'s frame stamp and class counters on its first hit in
    /// the current frame. Kept out of line so the repeat-hit path stays
    /// three instructions with no extra register pressure in `shape_style`.
    #[inline(never)]
    fn mark_hit(&mut self, slot: u32) {
        let prev = self.used[slot as usize];
        self.used[slot as usize] = self.frame | 1;
        self.dec_stamp_count(prev);
        self.this_hit += 1;
        self.touched = true;
    }

    /// Stamp `slot` as inserted this frame, adjusting class counters when
    /// `evicting` overwrites a previously held slot.
    #[inline]
    fn mark_inserted(&mut self, slot: u32, evicting: bool) {
        let prev = self.used[slot as usize];
        self.used[slot as usize] = self.frame;
        if evicting {
            if prev != self.frame {
                self.dec_stamp_count(prev);
                self.this_ins += 1;
            }
        } else {
            self.this_ins += 1;
        }
        self.last_inserted = slot;
        self.touched = true;
    }

    /// Store `shaped`, made for `key`'s request in `style` (the shaping
    /// style): under `Unbounded` when it is the unbounded shape, else under
    /// `key`. Returns the slot it went into.
    pub(crate) fn insert(
        &mut self,
        key: TextKey,
        content: &str,
        style: &TextStyle,
        shaped: Arc<ShapedText>,
    ) -> Slot {
        let target = match key.width().shaping_width() {
            Some(width) if shaped.equals_unbounded_shape(style, Some(width)) => {
                key.with_width(WidthKey::Unbounded)
            }
            _ => key,
        };
        let target_tag = tag_of(&target);
        let content = Box::from(content);
        // Fast check (~85 % of misses): if `target`'s home bucket is empty,
        // `target` cannot already be held, and since `remove` never fills an
        // empty bucket, `target_home` stays empty for the direct write below.
        let target_home = target_tag as usize & self.table.mask();
        let home_empty = self.table.is_empty_at(target_home);
        if !home_empty {
            // A held key (another text whose key hashed the same, or a shape
            // asked for again that no width serves) is replaced in place, its
            // fit and control byte with it, and marked hit: nothing left to
            // make room, so nothing is counted.
            let entries = &self.entries;
            if let Some(at) = self.table.position(target_tag, |bucket| {
                entries[usize::from(bucket.slot)].key == target
            }) {
                let slot = u32::from(self.table.buckets[at].slot);
                let bucket = Bucket::new(slot, target, &shaped, style);
                self.table.write_at(at, target_tag, bucket);
                let entry = &mut self.entries[slot as usize];
                entry.content = content;
                entry.shaped = shaped;
                entry.generation = next_generation(entry.generation);
                entry.fit = bucket.fit;
                self.drop_cuts(slot);
                self.visit(slot);
                return Slot(slot);
            }
        }
        let (slot, bucket, evicting) = if self.entries.len() < self.capacity {
            if self.entries.len() == self.entries.capacity() {
                // Doubling, but never past the capacity.
                let room = self.capacity - self.entries.len();
                self.entries
                    .reserve_exact(self.entries.len().max(16).min(room));
            }
            let slot = self.entries.len() as u32;
            let bucket = Bucket::new(slot, target, &shaped, style);
            self.entries.push(CacheEntry {
                key: target,
                content,
                shaped,
                generation: NonZeroU32::MIN,
                fit: bucket.fit,
            });
            (slot, bucket, false)
        } else {
            let slot = self.victim();
            let old_tag = tag_of(&self.entries[slot as usize].key);
            let mask = self.table.mask();
            let entries = &self.entries;
            self.table.remove(old_tag, slot as u16, |moved| {
                tag_of(&entries[usize::from(moved)].key) as usize & mask
            });
            let bucket = Bucket::new(slot, target, &shaped, style);
            let entry = &mut self.entries[slot as usize];
            entry.key = target;
            entry.content = content;
            entry.shaped = shaped;
            entry.generation = next_generation(entry.generation);
            entry.fit = bucket.fit;
            self.drop_cuts(slot);
            self.evictions += 1;
            (slot, bucket, true)
        };
        self.mark_inserted(slot, evicting);
        if home_empty {
            debug_assert!(self.table.is_empty_at(target_home));
            self.table.write_at(target_home, target_tag, bucket);
        } else {
            self.table.insert(target_tag, bucket);
        }
        Slot(slot)
    }

    #[inline]
    fn advance_hand(&mut self, slot: u32) {
        self.hand = if slot as usize + 1 == self.capacity {
            0
        } else {
            slot + 1
        };
    }

    /// The slot a full cache drops: [`Self::unpinned_victim`]'s pick, never
    /// a pinned slot. With no pin this is one branch more on an eviction.
    #[inline]
    fn victim(&mut self) -> u32 {
        let slot = self.unpinned_victim();
        if self.pinned.is_empty() || !self.is_pinned(slot) {
            return slot;
        }
        self.victim_past_pins()
    }

    /// [`Self::victim`] once its pick was pinned. Pinned words are the old
    /// stale hits (held off screen), so the tiers offer them first: the
    /// frame's first such pick rescues every pinned slot at once, marking
    /// each hit this frame (exact counters, as a hit does), so no scan of
    /// this frame meets one again, then picks again. One rescue a frame,
    /// at most [`Self::pin_cap`] marks, and only when eviction reaches the
    /// pinned slots. The tiers then never offer a pinned slot (none is
    /// stale or from the previous frame); the crowded tier may (one pinned
    /// since the rescue, inserted and not hit, or the hand's on a hit one),
    /// and the loop marks it and picks again, which ends: the tier moves
    /// its hand on, and fifteen sixteenths of the slots or more are never
    /// pinned.
    #[cold]
    #[inline(never)]
    fn victim_past_pins(&mut self) -> u32 {
        let hit = self.frame | 1;
        if !std::mem::replace(&mut self.rescued, true) {
            #[cfg(test)]
            {
                self.rescues.0 += 1;
            }
            for at in 0..self.pinned.len() {
                let slot = u32::from(self.pinned[at]);
                if self.used[slot as usize] != hit {
                    self.mark_hit(slot);
                    #[cfg(test)]
                    {
                        self.rescues.1 += 1;
                    }
                }
            }
        }
        loop {
            let slot = self.unpinned_victim();
            if !self.is_pinned(slot) {
                return slot;
            }
            // Only the crowded tier gets here (every slot pinned at the
            // rescue is hit this frame), and it moved its hand on. Marking
            // a slot pinned since keeps it from being offered again.
            if self.used[slot as usize] != hit {
                self.mark_hit(slot);
            }
        }
    }

    /// Whether `slot`'s shape is pinned.
    #[inline]
    fn is_pinned(&self, slot: u32) -> bool {
        self.pins.get(slot as usize).is_some_and(|&count| count > 0)
    }

    /// The most distinct slots pins may hold: a sixteenth of the cache (625
    /// at the engine's 10,000; none in a cache under 16), so a full cache
    /// always has slots to drop and one eviction rescues a bounded number.
    pub(crate) const fn pin_cap(&self) -> usize {
        self.capacity / 16
    }

    /// Keep `slot`'s shape from being dropped until as many
    /// [`Self::unpin`]s: one count more. `false`, counted in
    /// [`Self::pins_refused`], when it would make more than
    /// [`Self::pin_cap`] distinct pinned slots or its count is full; the
    /// shape stays cached as any other. The first pin allocates the counts.
    #[cold]
    pub(crate) fn pin(&mut self, slot: Slot) -> bool {
        let at = slot.0 as usize;
        let count = self.pins.get(at).copied().unwrap_or(0);
        if (count == 0 && self.pinned.len() >= self.pin_cap()) || count == u16::MAX {
            self.pins_refused += 1;
            return false;
        }
        if self.pins.is_empty() {
            self.pins = vec![0; self.capacity];
            self.pin_at = vec![0; self.capacity];
        }
        if count == 0 {
            // Below the cap, a sixteenth of at most 65,535 slots.
            self.pin_at[at] = self.pinned.len() as u16;
            self.pinned.push(slot.0 as u16);
        }
        self.pins[at] = count + 1;
        true
    }

    /// Release one count of `slot`'s pin ([`Self::pin`]): at zero its
    /// shape is dropped as any other again. Releasing a slot with no count
    /// is a caller's bug: a debug assert, and nothing in release.
    #[cold]
    pub(crate) fn unpin(&mut self, slot: Slot) {
        let at = slot.0 as usize;
        let Some(count) = self.pins.get_mut(at).filter(|count| **count > 0) else {
            debug_assert!(false, "{slot:?} released with no pin");
            return;
        };
        *count -= 1;
        if *count == 0 {
            let place = usize::from(self.pin_at[at]);
            self.pinned.swap_remove(place);
            if let Some(&moved) = self.pinned.get(place) {
                self.pin_at[usize::from(moved)] = place as u16;
            }
        }
    }

    /// The distinct slots pinned now.
    pub(crate) fn pinned(&self) -> usize {
        self.pinned.len()
    }

    /// Pins refused since the cache was made ([`Self::pin`]).
    pub(crate) const fn pins_refused(&self) -> u64 {
        self.pins_refused
    }

    /// The slot a live `handle` of this cache names, `None` for another
    /// cache's handle or a slot past the entries; `live` also asks that
    /// its generation still holds the slot's shape.
    pub(crate) fn slot_of_live_handle(&self, handle: ShapeHandle, live: bool) -> Option<Slot> {
        let entry = self.entries.get(usize::from(handle.slot))?;
        (handle.engine_tag == self.engine_tag && (!live || entry.generation == handle.generation))
            .then_some(Slot(u32::from(handle.slot)))
    }

    /// The slot a full cache drops, pinned or not:
    /// 1. Stale insert-only (`stale_ins > 0`): even stamps older than
    ///    `prev_frame` (including [`Self::OLD_INS`]).
    /// 2. Stale hit (`stale_hit > 0`): oldest odd stamp older than
    ///    `prev_frame` ([`Self::OLD_HIT`] first, else smallest odd stamp,
    ///    cached in `stale_floor` so entries from the same old frame evict
    ///    by SWAR scan without rescanning).
    /// 3. Inserted (not hit) in `prev_frame` (`prev_ins > 0`).
    /// 4. Hit in `prev_frame` (not yet used this frame, `prev_hit > 0`).
    /// 5. Crowded (every slot was hit or inserted this frame): counts the
    ///    crowded frame once, then drops in O(1) without scanning — taking
    ///    `hand` if not hit, else `last_inserted` if not hit, else `hand`.
    fn unpinned_victim(&mut self) -> u32 {
        let cap = self.capacity as u32;
        if self.stale_ins > 0 {
            let slot = self
                .find_stale_ins_from(self.hand)
                .expect("stale_ins > 0 guarantees a stale insert-only slot");
            self.advance_hand(slot);
            return slot;
        }
        if self.stale_hit > 0 {
            let floor = self.stale_floor;
            let floor_is_stale = floor == Self::OLD_HIT
                || ((floor & 1) == 1
                    && floor != (self.frame | 1)
                    && floor != (self.prev_frame | 1));
            let slot = if floor_is_stale {
                self.find_stamp_from(self.hand, floor).unwrap_or_else(|| {
                    let (best_slot, best_stamp) = self.find_oldest_stale_hit_from(self.hand);
                    self.stale_floor = best_stamp;
                    best_slot
                })
            } else {
                let (best_slot, best_stamp) = self.find_oldest_stale_hit_from(self.hand);
                self.stale_floor = best_stamp;
                best_slot
            };
            self.advance_hand(slot);
            return slot;
        }
        if self.prev_ins > 0 {
            let slot = self
                .find_stamp_from(self.hand, self.prev_frame)
                .expect("prev_ins > 0 guarantees a prev_frame insert slot");
            self.advance_hand(slot);
            return slot;
        }
        if self.prev_hit > 0 {
            let slot = self
                .find_stamp_from(self.hand, self.prev_frame | 1)
                .expect("prev_hit > 0 guarantees a prev_frame hit slot");
            self.advance_hand(slot);
            return slot;
        }
        if !self.crowded {
            self.crowded = true;
            self.crowded_frames += 1;
        }
        let hit = self.frame | 1;
        if self.used[self.hand as usize] != hit {
            let slot = self.hand;
            self.advance_hand(slot);
            return slot;
        }
        if self.last_inserted < cap && self.used[self.last_inserted as usize] != hit {
            return self.last_inserted;
        }
        let slot = self.hand;
        self.advance_hand(slot);
        slot
    }

    /// Mask keeping only the slots `< self.capacity` in the last 8-byte word
    /// of `self.used`.
    #[inline]
    fn last_word_mask(&self) -> u64 {
        if self.capacity.is_multiple_of(8) {
            u64::MAX
        } else {
            !(u64::MAX << (self.capacity % 8 * 8))
        }
    }

    /// Scan `self.used` eight slots per word in two linear passes
    /// (`first..words`, then `0..=first`, no modulo division), returning the
    /// first slot where `match_word(word)` sets the byte's high bit (`0x80`).
    #[inline]
    fn scan_words_from(&self, from: u32, mut match_word: impl FnMut(u64) -> u64) -> Option<u32> {
        let words = self.used.len() / 8;
        let held = self.last_word_mask();
        let first = from as usize / 8;
        let first_mask = u64::MAX << (from % 8 * 8);
        for word in first..words {
            #[cfg(test)]
            self.scan_word_steps.set(self.scan_word_steps.get() + 1);
            let at = word * 8;
            let bytes: [u8; 8] = self.used[at..at + 8].try_into().expect("a word");
            let mut hits = match_word(u64::from_le_bytes(bytes));
            if word == first {
                hits &= first_mask;
            }
            if word == words - 1 {
                hits &= held;
            }
            if hits != 0 {
                return Some((at + hits.trailing_zeros() as usize / 8) as u32);
            }
        }
        for word in 0..=first {
            #[cfg(test)]
            self.scan_word_steps.set(self.scan_word_steps.get() + 1);
            let at = word * 8;
            let bytes: [u8; 8] = self.used[at..at + 8].try_into().expect("a word");
            let mut hits = match_word(u64::from_le_bytes(bytes));
            if word == words - 1 {
                hits &= held;
            }
            if hits != 0 {
                return Some((at + hits.trailing_zeros() as usize / 8) as u32);
            }
        }
        None
    }

    /// First slot from `from` on whose stamp is even (insert-only or
    /// [`Self::OLD_INS`]) and belongs to neither `self.frame` nor
    /// `self.prev_frame`.
    fn find_stale_ins_from(&self, from: u32) -> Option<u32> {
        const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
        const HIGH: u64 = 0x8080_8080_8080_8080;
        let now = u64::from(self.frame) * 0x0101_0101_0101_0101;
        let prev = u64::from(self.prev_frame) * 0x0101_0101_0101_0101;
        self.scan_words_from(from, |word| {
            let even_high = (!word << 7) & HIGH;
            let d_now = word ^ now;
            let d_prev = word ^ prev;
            let not_now = (((d_now & LOW) + LOW) | d_now) & HIGH;
            let not_prev = (((d_prev & LOW) + LOW) | d_prev) & HIGH;
            even_high & not_now & not_prev
        })
    }

    /// Chronological fallback for Tier 2 (`stale_ins == 0 && stale_hit > 0`):
    /// returns `(slot, stamp)` for the oldest stale-hit slot from `from` on,
    /// returning immediately on [`Self::OLD_HIT`] and otherwise choosing the
    /// smallest odd stamp distinct from `self.frame | 1` and `self.prev_frame | 1`.
    fn find_oldest_stale_hit_from(&self, from: u32) -> (u32, u8) {
        let cap = self.capacity;
        let start = from as usize;
        let now_hit = self.frame | 1;
        let prev_hit = self.prev_frame | 1;
        let mut best_slot = 0_u32;
        let mut best_stamp = u8::MAX;
        for range in [start..cap, 0..start] {
            #[cfg(test)]
            self.scan_word_steps
                .set(self.scan_word_steps.get() + range.len().div_ceil(8) as u64);
            for (offset, &b) in self.used[range.clone()].iter().enumerate() {
                if (b & 1) == 0 || b == now_hit || b == prev_hit {
                    continue;
                }
                let slot = (range.start + offset) as u32;
                if b == Self::OLD_HIT {
                    return (slot, Self::OLD_HIT);
                }
                if b < best_stamp {
                    best_stamp = b;
                    best_slot = slot;
                }
            }
        }
        debug_assert_ne!(
            best_stamp,
            u8::MAX,
            "stale_hit > 0 guarantees a stale-hit slot"
        );
        (best_slot, best_stamp)
    }

    /// First slot from `from` on whose stamp equals `target` exactly.
    /// Uses zero-carry SWAR equality (`!(((d & LOW) + LOW) | d) & HIGH`) so
    /// masked-off lower lanes in `first` can never borrow into higher lanes.
    fn find_stamp_from(&self, from: u32, target: u8) -> Option<u32> {
        const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
        const HIGH: u64 = 0x8080_8080_8080_8080;
        let want = u64::from(target) * 0x0101_0101_0101_0101;
        self.scan_words_from(from, |word| {
            let diff = word ^ want;
            !(((diff & LOW) + LOW) | diff) & HIGH
        })
    }

    /// The entries held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// `key`'s bucket, if it is held.
    #[cfg(test)]
    fn bucket_of(&self, key: TextKey) -> Option<Bucket> {
        let entries = &self.entries;
        self.table.find(tag_of(&key), |bucket| {
            entries[usize::from(bucket.slot)].key == key
        })
    }

    /// Whether this frame has hit `slot`'s entry.
    #[cfg(test)]
    fn visited(&self, slot: u32) -> bool {
        self.used[slot as usize] == self.frame | 1
    }

    /// The keys held, in slot order, after checking the table against
    /// itself and the entries, the marks against the slots, and all six
    /// stamp-class counters against `used`.
    #[cfg(test)]
    fn keys(&self) -> Vec<TextKey> {
        assert_eq!(
            self.table
                .check(|slot| tag_of(&self.entries[usize::from(slot)].key)),
            self.entries.len(),
            "one bucket an entry"
        );
        let keys: Vec<TextKey> = self.entries.iter().map(|entry| entry.key).collect();
        for (slot, key) in keys.iter().enumerate() {
            assert_eq!(self.slot_of(*key), Some(slot as u32), "the table finds it");
            assert_eq!(
                self.entries[slot].fit,
                self.bucket_of(*key).expect("held").fit,
                "entry.fit mirrors bucket.fit"
            );
        }
        assert!(
            self.used.len().is_multiple_of(8) && self.used.len() - self.capacity < 8,
            "whole words, the last holding the last slot"
        );
        assert!(
            (self.hand as usize) < self.capacity,
            "the hand is on a slot"
        );
        assert!(
            self.entries.capacity() <= self.capacity,
            "the entries never grow past the capacity"
        );
        let held_used = &self.used[..self.entries.len()];
        let count_eq = |stamp: u8| {
            held_used
                .iter()
                .fold(0_u32, |acc, &b| acc + u32::from(b == stamp))
        };
        let stale_ins_actual = held_used.iter().fold(0_u32, |acc, &b| {
            acc + u32::from((b & 1) == 0 && b != self.frame && b != self.prev_frame)
        });
        let stale_hit_actual = held_used.iter().fold(0_u32, |acc, &b| {
            acc + u32::from((b & 1) == 1 && b != (self.frame | 1) && b != (self.prev_frame | 1))
        });
        assert_eq!(self.this_ins, count_eq(self.frame), "this_ins counter");
        assert_eq!(self.this_hit, count_eq(self.frame | 1), "this_hit counter");
        assert_eq!(self.prev_ins, count_eq(self.prev_frame), "prev_ins counter");
        assert_eq!(
            self.prev_hit,
            count_eq(self.prev_frame | 1),
            "prev_hit counter"
        );
        assert_eq!(self.stale_ins, stale_ins_actual, "stale_ins counter");
        assert_eq!(self.stale_hit, stale_hit_actual, "stale_hit counter");
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextEngine;
    use crate::engine::SHAPE_CACHE_CAPACITY;
    use crate::engine::tests::fresh;
    use crate::library::tests::tuffy;

    fn bucket(slot: u16) -> Bucket {
        Bucket {
            slot,
            fit: Bucket::FIT_NONE,
        }
    }

    /// Where each of `slots` sits in `table`, `None` for one not held.
    fn places(table: &ShapeTable, slots: &[u16]) -> Vec<Option<usize>> {
        slots
            .iter()
            .map(|&slot| {
                table
                    .controls
                    .iter()
                    .zip(&*table.buckets)
                    .position(|(&ctrl, b)| ctrl != ShapeTable::EMPTY && b.slot == slot)
            })
            .collect()
    }

    /// The slot `table` finds for `(tag, slot)`.
    fn found(table: &ShapeTable, (tag, slot): (u32, u16)) -> Option<u16> {
        table
            .find(tag, |bucket| bucket.slot == slot)
            .map(|bucket| bucket.slot)
    }

    /// Exhaustive soundness proof for the control byte's 3-bit `fit_tier`:
    /// for every `fit: u16` (0..=65,535) and boundary widths `px`, whenever
    /// `bucket.may_serve(px)` holds, `control_of(tag, fit) <= max_ctrl(px)`
    /// holds too, and `FIT_NONE` is always rejected by `max_ctrl(px)`.
    #[test]
    fn control_fit_tier_never_rejects_a_serving_bucket() {
        let widths = [
            0_u32,
            1,
            30,
            31,
            32,
            40,
            47,
            48,
            55,
            63,
            64,
            127,
            128,
            255,
            256,
            511,
            512,
            1_023,
            1_024,
            65_533,
            65_534,
            65_535,
            100_000,
            u32::MAX,
        ];
        let mut rejected_in_control = 0_usize;
        for fit in 0..=u16::MAX {
            let b = Bucket { slot: 0, fit };
            for top4 in [0_u32, 7, 15] {
                let tag = top4 << 28;
                let ctrl = control_of(tag, fit);
                assert_ne!(ctrl, ShapeTable::EMPTY);
                assert_eq!(ctrl & TAG4_MASK, top4 as u8);
                for &px in &widths {
                    let max_ctrl = 0x80 | (px_tier_of(px) << 4) | TAG4_MASK;
                    let control_allows = ctrl <= max_ctrl;
                    if b.may_serve(px) {
                        assert!(
                            control_allows,
                            "fit={fit} px={px} top4={top4}: ctrl {ctrl:#x} > max {max_ctrl:#x}"
                        );
                    } else if !control_allows {
                        rejected_in_control += 1;
                    }
                }
            }
        }
        // Positive anchor: FIT_NONE and narrow-vs-wide mismatches are rejected
        // by the control byte alone (including 30/40 px vs 72 px).
        assert!(rejected_in_control > 100_000);
        for px in [30_u32, 40] {
            let max_ctrl = 0x80 | (px_tier_of(px) << 4) | TAG4_MASK;
            assert!(
                control_of(0, 56) > max_ctrl,
                "56 px shape rejected at {px} px in control byte alone"
            );
            assert!(
                control_of(0, Bucket::FIT_NONE) > max_ctrl,
                "FIT_NONE rejected at {px} px in control byte alone"
            );
        }
        let max_1000 = 0x80 | (px_tier_of(1_000) << 4) | TAG4_MASK;
        assert!(
            control_of(0, 72) <= max_1000,
            "72 px shape allowed at 1000 px"
        );
        assert!(
            control_of(0, Bucket::FIT_NONE) > max_1000,
            "FIT_NONE rejected even at 1000 px"
        );
    }

    /// A run that wraps past the table's end, and removals that close the
    /// hole: the later buckets of the run move back, each to the hole when
    /// the hole is on its way from its home, and a bucket at its home
    /// stays. Every held bucket is found from its home after each change,
    /// with no gap before it; a removed one is not.
    #[test]
    fn the_table_closes_a_hole_across_its_end() {
        // A tag whose home in 8 buckets is `home`, its other bits `other`.
        let tag = |home: u32, other: u32| (other << 3) | home;
        let mut table = ShapeTable::new(8);
        let held = [
            (tag(6, 1), 0),
            (tag(6, 2), 1),
            (tag(7, 3), 2),
            (tag(6, 4), 3),
        ];
        let tag_for = |slot: u16| held.iter().find(|&&(_, s)| s == slot).expect("held").0;
        for (t, slot) in held {
            table.insert(t, bucket(slot));
        }
        assert_eq!(
            places(&table, &[0, 1, 2, 3]),
            [Some(6), Some(7), Some(0), Some(1)],
            "anchor: the run wraps past the end"
        );
        assert_eq!(table.check(tag_for), 4);
        for item in held {
            assert_eq!(found(&table, item), Some(item.1));
        }
        let mask = table.mask();
        // From the run's start: each later bucket moves back one.
        table.remove(held[0].0, 0, |s| tag_for(s) as usize & mask);
        assert_eq!(
            places(&table, &[0, 1, 2, 3]),
            [None, Some(6), Some(7), Some(0)]
        );
        // From its middle: slot 3 (home 6) moves back past the end.
        table.remove(held[2].0, 2, |s| tag_for(s) as usize & mask);
        assert_eq!(places(&table, &[1, 2, 3]), [Some(6), None, Some(7)]);
        assert_eq!(table.check(tag_for), 2);
        for item in [held[1], held[3]] {
            assert_eq!(found(&table, item), Some(item.1));
        }
        for item in [held[0], held[2]] {
            assert_eq!(found(&table, item), None);
        }

        // Slot 4 sits at its home, 0, between the hole at 7 and slot 2
        // (home 6) at 1: it stays, and slot 2 moves over it to the hole.
        let mut table = ShapeTable::new(8);
        let held = [
            (tag(6, 1), 0),
            (tag(0, 5), 4),
            (tag(6, 2), 1),
            (tag(6, 3), 2),
        ];
        let tag_for = |slot: u16| held.iter().find(|&&(_, s)| s == slot).expect("held").0;
        for (t, slot) in held {
            table.insert(t, bucket(slot));
        }
        assert_eq!(
            places(&table, &[0, 4, 1, 2]),
            [Some(6), Some(0), Some(7), Some(1)],
            "anchor"
        );
        table.remove(held[2].0, 1, |s| tag_for(s) as usize & mask);
        assert_eq!(
            places(&table, &[0, 4, 1, 2]),
            [Some(6), Some(0), None, Some(7)]
        );
        assert_eq!(table.check(tag_for), 3);
        for item in [held[0], held[1], held[3]] {
            assert_eq!(found(&table, item), Some(item.1));
        }

        // Singleton-run fast path: removing slot 4 (home 0, next slot 1 empty).
        table.remove(held[1].0, 4, |s| tag_for(s) as usize & mask);
        assert_eq!(
            places(&table, &[0, 4, 1, 2]),
            [Some(6), None, None, Some(7)]
        );
        assert_eq!(table.check(tag_for), 2);
    }

    /// Tags in one run: two whose 4-bit control tags differ, two that share
    /// a tag4 and differ below it, and one whose top bits are clear. Each
    /// is found, a stranger with a different tag4 misses without reading a
    /// bucket, and removals keep control bytes and buckets in lockstep.
    #[test]
    fn a_run_tells_tags_apart_by_control_byte_and_tag() {
        // Home 2 of 8, with `top` as the tag's top four bits.
        let tag = |top: u32, middle: u32| (top << 28) | (middle << 3) | 2;
        let held = [
            (tag(1, 0), 0),
            (tag(2, 0), 1),
            (tag(1, 1), 2),
            (tag(0, 0), 3),
        ];
        let tag_for = |slot: u16| held.iter().find(|&&(_, s)| s == slot).expect("held").0;
        let mut table = ShapeTable::new(8);
        for (t, slot) in held {
            table.insert(t, bucket(slot));
        }
        assert_eq!(
            places(&table, &[0, 1, 2, 3]),
            [Some(2), Some(3), Some(4), Some(5)],
            "anchor: one run"
        );
        assert_eq!(
            [2, 3, 4, 5].map(|at| table.controls[at]),
            [0xf1, 0xf2, 0xf1, 0xf0],
            "anchor: the first and third share a control byte"
        );
        assert_eq!(table.check(tag_for), 4);
        for item in held {
            assert_eq!(found(&table, item), Some(item.1));
            assert_eq!(
                table
                    .find_bounded(item.0, |b| b.slot == item.1)
                    .map(|b| b.slot),
                Some(item.1)
            );
        }
        // A stranger with a different tag4 misses without reading a bucket.
        assert_eq!(table.find(tag(3, 0), |_| true), None);
        assert_eq!(table.find_bounded(tag(3, 0), |_| true), None);
        let mask = table.mask();
        table.remove(held[1].0, 1, |s| tag_for(s) as usize & mask);
        assert_eq!(places(&table, &[0, 2, 3]), [Some(2), Some(3), Some(4)]);
        assert_eq!(table.check(tag_for), 3);
        for item in [held[0], held[2], held[3]] {
            assert_eq!(found(&table, item), Some(item.1));
        }
        assert_eq!(found(&table, held[1]), None);
        // The third shares its run's byte with the first: the slot tells
        // them apart. The last is its run's only 0xf0.
        table.remove(held[2].0, 2, |s| tag_for(s) as usize & mask);
        assert_eq!(places(&table, &[0, 2, 3]), [Some(2), None, Some(3)]);
        table.remove(held[3].0, 3, |s| tag_for(s) as usize & mask);
        assert_eq!(places(&table, &[0, 2, 3]), [Some(2), None, None]);
        assert_eq!(table.check(tag_for), 1);
        assert_eq!(found(&table, held[0]), Some(0));
    }

    /// The table against a plain list over a long random mix of inserts and
    /// removals, its tags crowded into the last four homes of 16 buckets
    /// with distinct and colliding top 4-bit control tags AND varying fit
    /// tiers, exercising both singleton fast-path and multi-bucket removal.
    #[test]
    fn the_table_holds_what_a_list_holds() {
        const SLOTS: u16 = 5;
        let mut table = ShapeTable::new(16);
        let mut held: Vec<(u32, u16, u16)> = Vec::new();
        let (mut inserts, mut removals, mut wrapped, mut distinct_ctrl) = (0, 0, 0, 0_u32);
        let fits = [16_u16, 48, 96, 300, Bucket::FIT_ASK, Bucket::FIT_NONE];
        let mut seed = 0x9e37_79b9_u32;
        for _ in 0..20_000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let pick = seed >> 8;
            if held.len() < usize::from(SLOTS) && (held.is_empty() || pick & 1 == 0) {
                let slot = (0..SLOTS)
                    .find(|slot| held.iter().all(|&(_, h, _)| h != *slot))
                    .expect("a free slot");
                let top = (pick >> 5) % 4;
                let home = 12 + ((pick >> 3) % 4);
                let mid = (pick >> 1) % 3;
                let fit = fits[(pick >> 7) as usize % fits.len()];
                let tag = (top << 28) | (mid << 4) | home;
                distinct_ctrl |= 1 << top;
                table.insert(tag, Bucket { slot, fit });
                held.push((tag, slot, fit));
                inserts += 1;
            } else {
                let (tag, slot, _) = held.swap_remove((pick >> 1) as usize % held.len());
                let mask = table.mask();
                table.remove(tag, slot, |moved| {
                    held.iter()
                        .find(|&&(_, s, _)| s == moved)
                        .expect("moved slot is held")
                        .0 as usize
                        & mask
                });
                removals += 1;
            }
            assert_eq!(
                table.check(|slot| {
                    held.iter()
                        .find(|&&(_, s, _)| s == slot)
                        .expect("slot is held")
                        .0
                }),
                held.len()
            );
            for &(tag, slot, fit) in &held {
                assert_eq!(found(&table, (tag, slot)), Some(slot));
                if fit == Bucket::FIT_NONE {
                    assert_eq!(
                        table.find_bounded(tag, |b| b.slot == slot).map(|b| b.slot),
                        Some(slot)
                    );
                } else {
                    let px = u32::from(fit);
                    assert_eq!(
                        table
                            .find_serving(tag, px, |b| b.slot == slot && b.may_serve(px))
                            .map(|b| b.slot),
                        Some(slot)
                    );
                }
            }
            wrapped += usize::from(table.controls[..4].iter().any(|&c| c != ShapeTable::EMPTY));
        }
        assert!(
            inserts > 5_000 && removals > 5_000 && wrapped > 1_000 && distinct_ctrl == 0b1111,
            "anchor: {inserts} inserts, {removals} removals, {wrapped} wrapped, ctrl {distinct_ctrl:#b}"
        );
    }

    /// Advance the plain slot-by-slot reference model by one frame.
    fn advance_model_frame(
        used: &mut [u8],
        frame: &mut u8,
        prev_frame: &mut u8,
        touched: &mut bool,
        crowded: &mut bool,
        resets: &mut usize,
    ) -> bool {
        *crowded = false;
        if !*touched {
            return false;
        }
        *touched = false;
        if *frame == ShapeCache::LAST_FRAME {
            for b in used {
                *b = if (ShapeCache::WRAP_SHIFT..ShapeCache::NO_PREV).contains(b) {
                    *b - ShapeCache::WRAP_SHIFT
                } else if (*b & 1) == 0 {
                    ShapeCache::OLD_INS
                } else {
                    ShapeCache::OLD_HIT
                };
            }
            *prev_frame = ShapeCache::LAST_FRAME - ShapeCache::WRAP_SHIFT;
            *frame = *prev_frame + 2;
            *resets += 1;
        } else {
            *prev_frame = *frame;
            *frame += 2;
        }
        true
    }

    /// Reference victim selection for the 5-tier age-clock model: returns
    /// `(slot, advance_hand, tier_index)` where `tier_index` is `0` stale_ins,
    /// `1` oldest stale_hit, `2` prev_ins, `3` prev_hit, `4` crowded.
    fn pick_model_victim(
        used: &[u8],
        hand: usize,
        last_inserted: usize,
        frame: u8,
        prev_frame: u8,
    ) -> (usize, bool, usize) {
        let room = used.len();
        if let Some(s) = (0..room)
            .map(|step| (hand + step) % room)
            .find(|&s| (used[s] & 1) == 0 && used[s] != frame && used[s] != prev_frame)
        {
            return (s, true, 0);
        }
        if let Some(s) = (0..room)
            .map(|step| (hand + step) % room)
            .find(|&s| used[s] == ShapeCache::OLD_HIT)
        {
            return (s, true, 1);
        }
        let mut best: Option<(usize, u8)> = None;
        for step in 0..room {
            let s = (hand + step) % room;
            let b = used[s];
            if (b & 1) == 1
                && b != (frame | 1)
                && b != (prev_frame | 1)
                && best.is_none_or(|(_, stamp)| b < stamp)
            {
                best = Some((s, b));
            }
        }
        if let Some((s, _)) = best {
            return (s, true, 1);
        }
        if let Some(s) = (0..room)
            .map(|step| (hand + step) % room)
            .find(|&s| used[s] == prev_frame)
        {
            return (s, true, 2);
        }
        if let Some(s) = (0..room)
            .map(|step| (hand + step) % room)
            .find(|&s| used[s] == prev_frame | 1)
        {
            return (s, true, 3);
        }
        if used[hand] != frame | 1 {
            (hand, true, 4)
        } else if last_inserted < room && used[last_inserted] != frame | 1 {
            (last_inserted, false, 4)
        } else {
            (hand, true, 4)
        }
    }

    /// Pick the next text for the reference-model stress loop, alternating
    /// crowded bursts, fresh-miss bursts, hot-subset hits, and full-pool mixes.
    fn pick_model_text(
        texts: &[String],
        room: usize,
        frames: usize,
        asked: usize,
        pick: usize,
    ) -> &str {
        if frames % 5 == 4 && asked < 3 * room {
            texts[asked % room].as_str()
        } else if frames % 5 == 4 {
            texts[room + (pick >> 2) % (2 * room)].as_str()
        } else if frames % 5 == 2 && asked < room {
            texts[room + (pick >> 2) % room].as_str()
        } else if pick & 2 == 0 {
            texts[(pick >> 2) % room.div_ceil(2)].as_str()
        } else {
            texts[(pick >> 2) % texts.len()].as_str()
        }
    }

    /// The cache against a plain slot-by-slot model of its five-tier age
    /// clock, over long mixes of hits, misses, idle frames (no lookups),
    /// crowded frames, and 62-frame shift wraps past `LAST_FRAME` (250).
    /// Every key, slot, frame byte, hand, counter, eviction count and crowded
    /// frame count must match after every single operation across rooms
    /// `1, 3, 7, 8, 9, 130`.
    #[test]
    fn the_cache_drops_what_a_frame_clock_drops() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |text: &str| TextKey::scaled_px(text, &style, None, 1.0);
        for room in [1_usize, 3, 7, 8, 9, 130] {
            let texts: Vec<String> = (0..room * 3).map(|index| format!("t{index}")).collect();
            let capacity = NonZeroU16::new(room as u16).expect("nonzero");
            let mut cache = ShapeCache::new(capacity);
            let (mut slots, mut used): (Vec<&str>, Vec<u8>) = (Vec::new(), Vec::new());
            let (mut frame, mut prev_frame) = (0_u8, ShapeCache::NO_PREV);
            let (mut touched, mut crowded) = (false, false);
            let (mut hand, mut last_inserted) = (0_usize, usize::MAX);
            let (mut evictions, mut crowded_frames) = (0_u64, 0_u64);
            let (mut hits, mut crossed, mut resets, mut idle_frames) = (0, 0, 0, 0);
            let (mut frames, mut asked, mut tiers) = (0_usize, 0_usize, [0_usize; 5]);
            let lookups = (room * 3 + 16) * 140;
            let mut seed = 0x2545_f491_u32;
            for _ in 0..lookups {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let pick = (seed >> 16) as usize;
                let long = frames % 5 == 4;
                if (long && asked == 3 * room + 4) || (!long && pick.is_multiple_of(4)) {
                    for step in 0..=usize::from(frames.is_multiple_of(11)) {
                        cache.begin_frame();
                        let advanced = advance_model_frame(
                            &mut used,
                            &mut frame,
                            &mut prev_frame,
                            &mut touched,
                            &mut crowded,
                            &mut resets,
                        );
                        idle_frames += usize::from(!advanced && step > 0);
                    }
                    frames += 1;
                    asked = 0;
                }
                let text = pick_model_text(&texts, room, frames, asked, pick);
                asked += 1;
                if let Some(slot) = cache.find(key(text), text, &style) {
                    let _ = cache.get(slot);
                    hits += 1;
                } else {
                    cache.insert(key(text), text, &style, Arc::clone(&shaped));
                }
                if let Some(at) = slots.iter().position(|held| *held == text) {
                    if used[at] != frame | 1 {
                        used[at] = frame | 1;
                        touched = true;
                    }
                } else if slots.len() < room {
                    last_inserted = slots.len();
                    slots.push(text);
                    used.push(frame);
                    touched = true;
                } else {
                    let (slot, advance, tier) =
                        pick_model_victim(&used, hand, last_inserted, frame, prev_frame);
                    tiers[tier] += 1;
                    if tier == 4 && !crowded {
                        crowded = true;
                        crowded_frames += 1;
                    }
                    crossed += usize::from(slot / 8 != hand / 8 || slot < hand);
                    slots[slot] = text;
                    used[slot] = frame;
                    last_inserted = slot;
                    touched = true;
                    if advance {
                        hand = (slot + 1) % room;
                    }
                    evictions += 1;
                }
                let expected: Vec<TextKey> = slots.iter().map(|text| key(text)).collect();
                assert_eq!(cache.keys(), expected, "room {room}");
                assert_eq!(&cache.used[..slots.len()], used, "room {room}");
                assert_eq!(
                    (
                        cache.frame,
                        cache.prev_frame,
                        cache.touched,
                        cache.hand as usize
                    ),
                    (frame, prev_frame, touched, hand),
                    "room {room}"
                );
                assert_eq!(
                    (cache.evictions, cache.crowded, cache.crowded_frames),
                    (evictions, crowded, crowded_frames),
                    "room {room}"
                );
            }
            println!(
                "room {room}: {hits} hits, {evictions} evictions (stale_ins {}, \
                 stale_hit {}, prev_ins {}, prev_hit {}, crowded {}), {crossed} crossed, \
                 {crowded_frames} crowded frames, {frames} frames, \
                 {idle_frames} idle, {resets} resets",
                tiers[0], tiers[1], tiers[2], tiers[3], tiers[4]
            );
            assert!(
                hits * 10 > lookups
                    && evictions as usize * 20 > lookups
                    && (crossed > 10 || room == 1)
                    && crowded_frames > 10
                    && resets > 0
                    && idle_frames > 0
                    && (tiers[0] > 0 || room == 1)
                    && (tiers[1] > 0 || room == 1)
                    && tiers[2] > 0
                    && tiers[3] > 0
                    && tiers[4] > 0,
                "anchor: room {room}: every path exercised"
            );
        }
    }

    /// The capacity's limit, 65,535 entries: slots 0 to 65,534 in 262,144
    /// buckets (1.25 MB). Such a cache fills, finds every key at its slot,
    /// drops in O(1) when crowded, wraps the hand past slot 65,534 back to
    /// 0, and on the next frame keeps slot 0, which it used.
    #[test]
    fn a_cache_at_the_capacity_limit_drops_as_any_other() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |index: usize| {
            let text = format!("t{index}");
            (TextKey::scaled_px(&text, &style, None, 1.0), text)
        };
        let mut cache = ShapeCache::new(NonZeroU16::MAX);
        assert_eq!(
            (cache.capacity, cache.table.buckets.len(), cache.used.len()),
            (65_535, 262_144, 65_536)
        );
        for index in 0..65_535 {
            let (key, text) = key(index);
            let slot = cache.insert(key, &text, &style, Arc::clone(&shaped));
            assert_eq!(slot, Slot(index as u32));
        }
        let held = cache.keys();
        assert_eq!((held.len(), cache.evictions), (65_535, 0), "full");

        cache.begin_frame();
        let (one, text) = key(65_535);
        let slot = cache.insert(one, &text, &style, Arc::clone(&shaped));
        assert_eq!(
            (slot, cache.evictions, cache.hand, cache.crowded_frames),
            (Slot(0), 1, 1, 0)
        );
        assert_eq!(cache.slot_of(held[0]), None, "slot 0's key is out");

        for slot in 0..65_535 {
            let _ = cache.get(Slot(slot));
        }
        let (two, text) = key(65_536);
        let slot = cache.insert(two, &text, &style, Arc::clone(&shaped));
        assert_eq!(
            (slot, cache.evictions, cache.hand, cache.crowded_frames),
            (Slot(1), 2, 2, 1),
            "every entry hit: the hand's slot, and the frame is crowded"
        );
        let _ = cache.get(Slot(1));
        cache.hand = 65_534;
        let (three, text) = key(65_537);
        let slot = cache.insert(three, &text, &style, Arc::clone(&shaped));
        assert_eq!(
            (slot, cache.hand, cache.crowded_frames),
            (Slot(65_534), 0, 1),
            "the hand wraps, with no second crowded count"
        );
        let keys = cache.keys();
        assert_eq!((keys[0], keys[1], keys[65_534]), (one, two, three));
        assert_eq!(keys[2..65_534], held[2..65_534]);

        cache.begin_frame();
        let _ = cache.get(Slot(0));
        let (four, text) = key(65_538);
        let slot = cache.insert(four, &text, &style, Arc::clone(&shaped));
        assert_eq!(
            (slot, cache.hand),
            (Slot(65_534), 0),
            "prev_ins (65,534) goes before any prev_hit or this_hit slot"
        );
        assert_eq!(cache.keys()[0], one);
    }

    /// A frame byte stamped any number of active or idle frames ago never
    /// aliases this frame or `prev_frame`: idle frames skip advancing so
    /// recency is preserved, and active frames remap cleanly every 126
    /// frames past `LAST_FRAME`.
    #[test]
    fn an_old_frame_never_reads_as_this_one() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let mut cache = ShapeCache::new(NonZeroU16::new(9).expect("nonzero"));
        for index in 0..9 {
            let text = format!("t{index}");
            let key = TextKey::scaled_px(&text, &style, None, 1.0);
            cache.insert(key, &text, &style, Arc::clone(&shaped));
        }
        for slot in 0..9 {
            let _ = cache.get(Slot(slot));
        }
        for frames in 1..=600 {
            cache.begin_frame();
            assert!(
                (0..9).all(|slot| !cache.visited(slot)),
                "{frames} idle frames on, no entry is used this frame"
            );
        }
        assert_eq!(cache.prev_hit, 9, "idle frames preserved retained recency");
        for active in 1..=600 {
            let _ = cache.get(Slot(0));
            cache.begin_frame();
            assert!(
                (0..9).all(|slot| !cache.visited(slot)),
                "{active} active frames on, no entry reads as used this frame"
            );
            if active >= 2 {
                assert_eq!(
                    (
                        cache.this_ins,
                        cache.this_hit,
                        cache.prev_ins,
                        cache.prev_hit
                    ),
                    (0, 0, 0, 1),
                    "frame {active}: only slot 0 belongs to prev_frame; slots 1..9 never alias"
                );
            }
        }
        let key = TextKey::scaled_px("new", &style, None, 1.0);
        let evicted = cache.insert(key, "new", &style, Arc::clone(&shaped));
        assert_ne!(evicted, Slot(0), "slot 0 (used last frame) stays");
        assert_eq!(
            (cache.evictions, cache.crowded_frames),
            (1, 0),
            "a miss drops a stale entry without crowding"
        );
    }

    /// A stale slot whose stamp differs from `self.frame` ONLY in bit 7
    /// (`d_now == 0x80`, e.g. stamp `0` at `frame == 128` or `OLD == 254` at
    /// `frame == 126`) must still be detected by `find_stale_from`'s SWAR
    /// non-zero test (`(((d & LOW) + LOW) | d) & HIGH`).
    #[test]
    fn stale_slot_differing_only_in_high_bit_is_found() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let mut cache = ShapeCache::new(NonZeroU16::new(9).expect("nonzero"));
        for index in 0..9 {
            let text = format!("h{index}");
            let key = TextKey::scaled_px(&text, &style, None, 1.0);
            cache.insert(key, &text, &style, Arc::clone(&shaped));
        }
        // Advance 64 active frames hitting slots 1..9 so slot 0 keeps stamp 0
        // while `frame` reaches 128 (`0 ^ 128 == 0x80`).
        for _ in 0..64 {
            for slot in 1..9 {
                let _ = cache.get(Slot(slot));
            }
            cache.begin_frame();
        }
        assert_eq!((cache.frame, cache.used[0]), (128, 0));
        let key = TextKey::scaled_px("replace0", &style, None, 1.0);
        let evicted = cache.insert(key, "replace0", &style, Arc::clone(&shaped));
        assert_eq!(evicted, Slot(0), "stale slot 0 (0 ^ 128 == 0x80) is found");
        assert_eq!(cache.keys().len(), 9);

        // Advance through two wraps past LAST_FRAME (250) and up to frame 126,
        // keeping slots 1..9 hot so slot 0 ages to `OLD_INS` (254, `254 ^ 126 == 0x80`).
        for _ in 0..127 {
            for slot in 1..9 {
                let _ = cache.get(Slot(slot));
            }
            cache.begin_frame();
        }
        assert_eq!((cache.frame, cache.used[0]), (126, ShapeCache::OLD_INS));
        let key2 = TextKey::scaled_px("replace0_old", &style, None, 1.0);
        let evicted2 = cache.insert(key2, "replace0_old", &style, Arc::clone(&shaped));
        assert_eq!(
            evicted2,
            Slot(0),
            "stale OLD_INS slot 0 (254 ^ 126 == 0x80) is found"
        );
        assert_eq!(cache.keys().len(), 9);
    }

    /// A hit compares the text, not only its key: the same key with other
    /// text stands for a hash collision, which no two real texts can be
    /// made to stage. The key's own slot and the `Unbounded` slot a
    /// fitting bounded request is served from both compare it. A shape
    /// stored under a held key replaces that entry in place, even in a full
    /// cache: no second entry, no eviction counted, and the entry is marked
    /// hit.
    #[test]
    fn a_hit_compares_content() {
        let library = tuffy();
        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = TextStyle::default();
        let unbounded = TextKey::scaled_px("alpha", &style, None, 1.0);
        let bounded = TextKey::scaled_px("alpha", &style, Some(400), 1.0);
        let shaped = Arc::new(fresh(&library, "alpha", &style, 1.0, None));
        let slot = cache.insert(unbounded, "alpha", &style, shaped);
        assert_eq!(cache.keys(), [unbounded]);
        assert_eq!(cache.find(unbounded, "alpha", &style), Some(slot));
        assert_eq!(
            cache.find(bounded, "alpha", &style),
            Some(slot),
            "anchor: alpha fits at 400, so the unbounded slot serves it"
        );
        assert_eq!(cache.find(unbounded, "omega", &style), None);
        assert_eq!(cache.find(bounded, "omega", &style), None);

        let beta = TextKey::scaled_px("beta", &style, None, 1.0);
        let shaped = Arc::new(fresh(&library, "beta", &style, 1.0, None));
        cache.insert(beta, "beta", &style, shaped);
        assert_eq!(cache.keys(), [unbounded, beta], "anchor: full");
        assert!(!cache.visited(slot.0), "anchor: alpha is not marked hit");
        let omega = Arc::new(fresh(&library, "omega", &style, 1.0, None));
        assert_eq!(
            cache.insert(unbounded, "omega", &style, Arc::clone(&omega)),
            slot
        );
        assert_eq!(
            (cache.keys(), cache.evictions),
            (vec![unbounded, beta], 0),
            "replaced in place"
        );
        assert!(cache.visited(slot.0), "and marked hit");
        assert_eq!(cache.find(unbounded, "alpha", &style), None);
        assert_eq!(cache.find(unbounded, "omega", &style), Some(slot));
        assert!(Arc::ptr_eq(cache.get(slot), &omega));
    }

    /// A bounded request is served from the `Unbounded` entry only when
    /// that shape fits its width and holds its text: a wide request is, a
    /// request at half the text's width is not and finds its own entry, and
    /// other text is never served, fitting or not.
    #[test]
    fn a_bounded_hit_reads_the_unbounded_entry_only_when_it_fits() {
        let library = tuffy();
        let mut cache = ShapeCache::new(NonZeroU16::new(4).expect("nonzero"));
        let style = TextStyle::default();
        let text = "alpha beta gamma";
        let key = |px| TextKey::scaled_px(text, &style, px, 1.0);
        let whole = fresh(&library, text, &style, 1.0, None);
        let width = whole.size().width;
        let slot = cache.insert(key(None), text, &style, Arc::new(whole));
        let wide = key(Some(width.ceil() as u32 + 50));
        let narrow_px = (width / 2.0) as u32;
        let narrow = key(Some(narrow_px));
        assert_eq!(
            cache.find(wide, text, &style),
            Some(slot),
            "it fits: served from the unbounded entry"
        );
        assert_eq!(
            cache.find(narrow, text, &style),
            None,
            "it wraps at half its width: not served from the unbounded entry"
        );
        let wrapped = fresh(&library, text, &style, 1.0, Some(narrow_px as f32));
        assert!(
            wrapped.size().height > cache.shaped(slot).size().height,
            "anchor: it wraps"
        );
        let own = cache.insert(narrow, text, &style, Arc::new(wrapped));
        assert_ne!(own, slot, "anchor: the wrapped shape has its own entry");
        assert_eq!(cache.find(narrow, text, &style), Some(own));
        assert_eq!(cache.find(wide, text, &style), Some(slot));
        for request in [wide, narrow] {
            assert_eq!(
                cache.find(request, "other text", &style),
                None,
                "other text under the same key is never served"
            );
        }
    }

    /// The bucket's fit is the shape's own: a request is served from the
    /// `Unbounded` entry from the shape's narrowest fitting width up, and
    /// not one pixel narrower, where the shape does not fit either.
    #[test]
    fn the_unbounded_entry_serves_from_its_fit() {
        let library = tuffy();
        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = TextStyle::default();
        let text = "alpha beta gamma";
        let key = |px| TextKey::scaled_px(text, &style, Some(px), 1.0);
        let whole = fresh(&library, text, &style, 1.0, None);
        let fit = whole.min_fit_px(&style).expect("it fits from its width");
        assert!(
            fit as f32 >= whole.size().width && fit > 1,
            "anchor: {fit} px"
        );
        assert!(
            !whole.fits(&style, Some((fit - 1) as f32)),
            "anchor: one pixel short"
        );
        let slot = cache.insert(
            TextKey::scaled_px(text, &style, None, 1.0),
            text,
            &style,
            Arc::new(whole),
        );
        assert_eq!(
            cache.find(key(fit), text, &style),
            Some(slot),
            "served at its fit"
        );
        assert_eq!(
            cache.find(key(fit - 1), text, &style),
            None,
            "not one pixel short"
        );
    }

    /// A shape too wide for a bucket to hold its fit is asked at each
    /// request: served where it fits, not where it does not.
    #[test]
    fn a_shape_too_wide_for_its_bucket_is_asked() {
        let library = tuffy();
        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = TextStyle::default();
        let text = "W".repeat(8_000);
        let key = |px| TextKey::scaled_px(&text, &style, px, 1.0);
        let whole = fresh(&library, &text, &style, 1.0, None);
        let fit = whole.min_fit_px(&style).expect("it fits from its width");
        assert!(
            fit > u32::from(Bucket::FIT_ASK),
            "anchor: {fit} px is past a bucket"
        );
        let slot = cache.insert(key(None), &text, &style, Arc::new(whole));
        let bucket = cache.bucket_of(key(None)).expect("held");
        assert_eq!(bucket.fit, Bucket::FIT_ASK, "anchor: the shape is asked");
        assert_eq!(
            cache.find(key(Some(fit)), &text, &style),
            Some(slot),
            "it fits"
        );
        assert_eq!(
            cache.find(key(Some(fit + 50_000)), &text, &style),
            Some(slot),
            "it fits"
        );
        assert_eq!(
            cache.find(key(Some(fit - 1)), &text, &style),
            None,
            "it does not"
        );
        assert_eq!(
            cache.find(key(Some(400)), &text, &style),
            None,
            "it does not"
        );
        let past_a_bucket = u32::midpoint(fit, u32::from(Bucket::FIT_ASK));
        assert_eq!(
            cache.find(key(Some(past_a_bucket)), &text, &style),
            None,
            "it does not, at a width past what a bucket holds"
        );
    }

    /// A bucket holds a fit up to 65,533 px as it is and asks the shape
    /// from 65,534 px; a shape that fits no width is served at none, not
    /// even at a width past what a bucket holds.
    #[test]
    fn a_bucket_holds_its_fit_to_65_533_px() {
        let cases = [
            (None, Bucket::FIT_NONE),
            (Some(0), 0),
            (Some(65_533), 65_533),
            (Some(65_534), Bucket::FIT_ASK),
            (Some(65_535), Bucket::FIT_ASK),
            (Some(65_536), Bucket::FIT_ASK),
            (Some(u32::MAX), Bucket::FIT_ASK),
        ];
        for (min_fit_px, fit) in cases {
            assert_eq!(Bucket::fit_of(min_fit_px), fit, "{min_fit_px:?}");
        }
        let bucket = |fit| Bucket { slot: 0, fit };
        assert!(!bucket(65_533).may_serve(65_532));
        assert!(bucket(65_533).may_serve(65_533));
        assert!(!bucket(Bucket::FIT_ASK).may_serve(65_533));
        assert!(bucket(Bucket::FIT_ASK).may_serve(65_534));
        assert!(bucket(Bucket::FIT_ASK).may_serve(u32::MAX));
        for px in [0, 65_534, 65_535, 65_536, u32::MAX] {
            assert!(!bucket(Bucket::FIT_NONE).may_serve(px), "{px}");
        }

        // Right-to-left text fits no width but its own, anchored at it.
        let library = tuffy();
        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = TextStyle::default();
        let text = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} 42";
        let key = |px| TextKey::scaled_px(text, &style, px, 1.0);
        let whole = fresh(&library, text, &style, 1.0, None);
        assert_eq!(whole.min_fit_px(&style), None, "anchor: it fits no width");
        cache.insert(key(None), text, &style, Arc::new(whole));
        for px in [400, 70_000, crate::MAX_EXACT_PX] {
            assert_eq!(cache.find(key(Some(px)), text, &style), None, "{px} px");
        }
    }

    /// A shape stored under a held key takes over the bucket's fit and
    /// control byte's fit tier too: a wider shape is not served at the
    /// narrower shape's width, and a narrower shape replaces a wider one's
    /// tier so it IS served at its narrower width.
    #[test]
    fn a_replaced_entry_takes_its_shapes_fit() {
        let library = tuffy();
        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = TextStyle::default();
        let unbounded = TextKey::scaled_px("alpha", &style, None, 1.0);
        let at = |px| TextKey::scaled_px("alpha", &style, Some(px), 1.0);
        let narrow = fresh(&library, "alpha", &style, 1.0, None);
        let narrow_fit = narrow.min_fit_px(&style).expect("it fits");
        let slot = cache.insert(unbounded, "alpha", &style, Arc::new(narrow));
        let text = "alpha beta gamma delta";
        let wide = fresh(&library, text, &style, 1.0, None);
        let wide_fit = wide.min_fit_px(&style).expect("it fits");
        assert!(
            wide_fit > narrow_fit + 10
                && fit_tier_of(wide_fit as u16) > fit_tier_of(narrow_fit as u16),
            "anchor: {wide_fit} vs {narrow_fit} px span distinct fit tiers"
        );
        assert_eq!(cache.insert(unbounded, text, &style, Arc::new(wide)), slot);
        assert_eq!(
            cache.find(at(narrow_fit + 5), text, &style),
            None,
            "the wider shape does not fit at the narrower one's width"
        );
        assert_eq!(cache.find(at(wide_fit), text, &style), Some(slot));
        // Now replace back with the narrower shape: the control byte's fit
        // tier must lower so `narrow_fit` is served again (catches stale ctrl).
        let narrow_again = fresh(&library, "alpha", &style, 1.0, None);
        assert_eq!(
            cache.insert(unbounded, "alpha", &style, Arc::new(narrow_again)),
            slot
        );
        assert_eq!(
            cache.find(at(narrow_fit), "alpha", &style),
            Some(slot),
            "control byte's fit tier updated to allow the narrower shape"
        );
        assert_eq!(cache.keys(), [unbounded]);
    }

    /// Two texts whose keys in `width`'s lane share the low 32 bits of
    /// their hashes, found by searching about 80,000 texts.
    fn texts_sharing_a_tag(style: &TextStyle, width: Option<u32>) -> (String, String) {
        let key = |text: &str| TextKey::scaled_px(text, style, width, 1.0);
        let mut seen = std::collections::HashMap::new();
        let (first, second) = (0..1_000_000_u32)
            .map(|index| format!("c{index}"))
            .find_map(|text| {
                seen.insert(tag_of(&key(&text)), text.clone())
                    .map(|earlier| (earlier, text))
            })
            .expect("a shared tag within a million texts");
        assert_ne!(key(&first), key(&second), "anchor: two keys");
        assert_eq!(
            tag_of(&key(&first)),
            tag_of(&key(&second)),
            "anchor: one tag"
        );
        (first, second)
    }

    /// Two keys that share a tag: the table cannot tell them apart, so the
    /// cache compares the whole key, in each of its probes (a key's own,
    /// the `Unbounded` one, and an insert's look for a held key).
    #[test]
    fn keys_that_share_a_tag_are_told_apart() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |text: &str, width| TextKey::scaled_px(text, &style, width, 1.0);
        let (first, second) = texts_sharing_a_tag(&style, None);

        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let one = cache.insert(key(&first, None), &first, &style, Arc::clone(&shaped));
        let two = cache.insert(key(&second, None), &second, &style, Arc::clone(&shaped));
        assert_ne!(one, two);
        assert_eq!(cache.keys(), [key(&first, None), key(&second, None)]);
        assert_eq!(cache.find(key(&first, None), &first, &style), Some(one));
        assert_eq!(cache.find(key(&second, None), &second, &style), Some(two));
        assert_eq!(
            cache.find(key(&second, Some(10_000)), &second, &style),
            Some(two),
            "the `Unbounded` probe passes the first's entry by"
        );
        let mask = cache.table.mask();
        let home = tag_of(&key(&first, None)) as usize & mask;
        assert_eq!(
            cache.table.buckets[(home + 1) & mask].slot,
            two.0 as u16,
            "anchor: the second sits past the first, in the same run"
        );

        let third = key("third", None);
        cache.insert(third, "third", &style, Arc::clone(&shaped));
        assert_eq!(cache.find(key(&first, None), &first, &style), None);
        assert_eq!(cache.find(key(&second, None), &second, &style), Some(two));
        assert_eq!(cache.keys(), [third, key(&second, None)]);

        let wrapped = Arc::new(fresh(&library, "alpha beta", &style, 1.0, Some(30.0)));
        let (first, second) = texts_sharing_a_tag(&style, Some(30));
        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let one = cache.insert(key(&first, Some(30)), &first, &style, Arc::clone(&wrapped));
        let two = cache.insert(
            key(&second, Some(30)),
            &second,
            &style,
            Arc::clone(&wrapped),
        );
        assert_eq!(
            cache.keys(),
            [key(&first, Some(30)), key(&second, Some(30))],
            "anchor: held under their own widths"
        );
        assert_eq!(cache.find(key(&first, Some(30)), &first, &style), Some(one));
        assert_eq!(
            cache.find(key(&second, Some(30)), &second, &style),
            Some(two)
        );
    }

    /// A full small cache of bounded entries beside their texts' unbounded
    /// ones, its runs crowded, so some of each kind sit past their home
    /// bucket: a bounded request finds its own entry whether or not it was
    /// displaced, a wide one is served from the unbounded entry, and a
    /// request with no width finds that entry too.
    #[test]
    fn displaced_entries_are_found_in_every_lane() {
        let library = tuffy();
        let style = TextStyle::default();
        let long = "alpha beta gamma delta";
        let whole = Arc::new(fresh(&library, long, &style, 1.0, None));
        let wrapped = Arc::new(fresh(&library, long, &style, 1.0, Some(30.0)));
        let fit = whole.min_fit_px(&style).expect("it fits from its width");
        assert!(fit > 30, "anchor: the whole shape does not fit at 30 px");
        let key = |text: &str, px| TextKey::scaled_px(text, &style, px, 1.0);
        let mut cache = ShapeCache::new(NonZeroU16::new(256).expect("nonzero"));
        let texts: Vec<String> = (0..128).map(|index| format!("d{index}")).collect();
        let mut slots = Vec::new();
        for text in &texts {
            let unbounded = cache.insert(key(text, None), text, &style, Arc::clone(&whole));
            let bounded = cache.insert(key(text, Some(30)), text, &style, Arc::clone(&wrapped));
            assert_ne!(
                unbounded, bounded,
                "anchor: the wrapped shape has its own entry"
            );
            slots.push((unbounded, bounded));
        }
        assert_eq!(cache.keys().len(), 256, "anchor: full, nothing dropped");
        let mask = cache.table.mask();
        let displaced = |held: TextKey| {
            let entries = &cache.entries;
            let at = cache
                .table
                .position(tag_of(&held), |bucket| {
                    entries[usize::from(bucket.slot)].key == held
                })
                .expect("held");
            at != tag_of(&held) as usize & mask
        };
        let (mut bounded_past, mut unbounded_past) = (0, 0);
        for (text, &(unbounded, bounded)) in texts.iter().zip(&slots) {
            bounded_past += usize::from(displaced(key(text, Some(30))));
            unbounded_past += usize::from(displaced(key(text, None)));
            assert_eq!(cache.find(key(text, Some(30)), text, &style), Some(bounded));
            assert_eq!(
                cache.find(key(text, Some(fit)), text, &style),
                Some(unbounded)
            );
            assert_eq!(cache.find(key(text, None), text, &style), Some(unbounded));
        }
        assert!(
            bounded_past > 0 && unbounded_past > 0,
            "anchor: displaced entries of both kinds ({bounded_past} bounded, \
             {unbounded_past} unbounded)"
        );
    }

    /// Lookup order within a frame for [`against_least_recently_used`].
    #[derive(Clone, Copy, Debug)]
    enum Order {
        HotFirst,
        YoungFirst,
        /// Splits `hot` into `period` disjoint sets and touches only set
        /// `frame % period` each frame (e.g. `Rotating(3)` for period-3
        /// rotation of sets A, B, C), with `young` misses every frame.
        Rotating(usize),
    }

    /// Shapes per frame, once warm, of the cache and of least-recently-used
    /// order (F-354's) on the same lookups, plus `crowded_frames`.
    fn against_least_recently_used(
        capacity: NonZeroU16,
        (hot, new, lives): (usize, usize, usize),
        order_kind: Order,
        warm: usize,
        counted: usize,
    ) -> (usize, usize, u64) {
        use std::collections::{BTreeMap, HashMap};

        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |text: &str| TextKey::scaled_px(text, &style, None, 1.0);
        let mut cache = ShapeCache::new(capacity);
        let (mut stamps, mut order) = (HashMap::new(), BTreeMap::new());
        let hot: Vec<(TextKey, String)> = (0..hot)
            .map(|index| format!("h{index}"))
            .map(|text| (key(&text), text))
            .collect();
        let (mut made, mut least) = (0_usize, 0_usize);
        let mut stamp = 0_u64;
        for frame in 0..warm + counted {
            cache.begin_frame();
            let counts = frame >= warm;
            let born = frame.saturating_sub(lives - 1)..=frame;
            let young: Vec<(TextKey, String)> = born
                .flat_map(|birth| (0..new).map(move |index| (birth, index)))
                .map(|(birth, index)| format!("n{birth}.{index}"))
                .map(|text| (key(&text), text))
                .collect();
            let mut step = |(asked, text): &(TextKey, String)| {
                if let Some(slot) = cache.find(*asked, text, &style) {
                    let _ = cache.get(slot);
                } else {
                    cache.insert(*asked, text, &style, Arc::clone(&shaped));
                    made += usize::from(counts);
                }
                stamp += 1;
                if let Some(old) = stamps.insert(text.clone(), stamp) {
                    order.remove(&old);
                } else {
                    least += usize::from(counts);
                    if stamps.len() > usize::from(capacity.get()) {
                        let (_, out) = order.pop_first().expect("a held text");
                        stamps.remove(&out);
                    }
                }
                order.insert(stamp, text.clone());
            };
            match order_kind {
                Order::HotFirst => {
                    for pair in &hot {
                        step(pair);
                    }
                    for pair in &young {
                        step(pair);
                    }
                }
                Order::YoungFirst => {
                    for pair in &young {
                        step(pair);
                    }
                    for pair in &hot {
                        step(pair);
                    }
                }
                Order::Rotating(period) => {
                    let bucket = frame % period;
                    for (idx, pair) in hot.iter().enumerate() {
                        if idx % period == bucket {
                            step(pair);
                        }
                    }
                    for pair in &young {
                        step(pair);
                    }
                }
            }
        }
        (made, least, cache.crowded_frames)
    }

    /// Gate (e) of F-353: at the engine's capacity, on every row (including
    /// young-before-hot rows and period-3 rotating hot sets with both
    /// `lives = 1` and `lives = 2`) the cache makes no more shapes a frame
    /// than least-recently-used order, and the over-capacity row triggers
    /// `crowded_frames`. Long, so ignored: run in release with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore = "long: run in release with --ignored --nocapture"]
    fn the_cache_against_least_recently_used() {
        for (row, order, expects_crowded) in [
            ((990, 10, 1), Order::HotFirst, false),
            ((9_000, 100, 3), Order::HotFirst, false),
            ((9_500, 100, 3), Order::HotFirst, false),
            ((9_500, 50, 8), Order::HotFirst, false),
            ((9_890, 10, 10), Order::HotFirst, false),
            ((9_900, 100, 1), Order::HotFirst, false),
            ((9_990, 10, 1), Order::HotFirst, false),
            ((10_500, 10, 1), Order::HotFirst, true),
            ((9_990, 10, 1), Order::YoungFirst, false),
            ((9_999, 1, 1), Order::YoungFirst, false),
            ((9_000, 100, 1), Order::Rotating(3), false),
            ((9_900, 10, 1), Order::Rotating(3), false),
            ((9_000, 50, 2), Order::Rotating(3), false),
        ] {
            let (made, least, crowded) =
                against_least_recently_used(SHAPE_CACHE_CAPACITY, row, order, 100, 200);
            let (hot, new, lives) = row;
            println!(
                "{hot} hot, {new} new a frame living {lives} ({order:?}): cache {:.1}, least \
                 recently used {:.1} shapes a frame (floor {new}, crowded {crowded})",
                made as f64 / 200.0,
                least as f64 / 200.0,
            );
            assert!(
                made <= least,
                "{row:?} ({order:?}): {made} shapes against {least}"
            );
            assert_eq!(
                crowded > 0,
                expects_crowded,
                "{row:?} ({order:?}): crowded_frames {crowded}"
            );
        }
    }

    /// Scaled rows at capacity 100: hot-first, young-before-hot, two-frame
    /// alternating hot sets, period-3 rotating hot sets (`lives = 1` and
    /// `lives = 2`), nearly-full crowded burst, and over-capacity.
    #[test]
    fn a_frame_keeps_the_texts_it_uses() {
        let capacity = NonZeroU16::new(100).expect("nonzero");
        for (row, order, floor, expects_crowded) in [
            ((9, 1, 1), Order::HotFirst, true, false),
            ((90, 1, 3), Order::HotFirst, true, false),
            ((95, 1, 3), Order::HotFirst, true, false),
            ((95, 1, 5), Order::HotFirst, true, false),
            ((89, 1, 10), Order::HotFirst, true, false),
            ((99, 1, 1), Order::HotFirst, true, false),
            ((105, 1, 1), Order::HotFirst, false, true),
            ((99, 1, 1), Order::YoungFirst, true, false),
            ((90, 10, 1), Order::YoungFirst, true, false),
            ((90, 1, 1), Order::Rotating(3), true, false),
            ((90, 1, 2), Order::Rotating(3), true, false),
            ((90, 1, 1), Order::Rotating(5), true, false),
            ((90, 1, 2), Order::Rotating(5), true, false),
        ] {
            let (made, least, crowded) = against_least_recently_used(capacity, row, order, 30, 60);
            assert!(
                made <= least,
                "{row:?} ({order:?}): {made} shapes against {least}"
            );
            let (hot, new, _) = row;
            if floor {
                assert_eq!((made, least), (new * 60, new * 60), "{row:?} ({order:?})");
            } else {
                assert_eq!(
                    least,
                    (hot + new) * 60,
                    "anchor: {row:?} remakes every text"
                );
            }
            assert_eq!(
                crowded > 0,
                expects_crowded,
                "{row:?} ({order:?}): crowded_frames {crowded}"
            );
        }

        // Two-frame alternating hot set: 45 even + 45 odd + 1 new/frame = 91 < 100.
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |text: &str| TextKey::scaled_px(text, &style, None, 1.0);
        let mut cache = ShapeCache::new(capacity);
        let even: Vec<(TextKey, String)> = (0..45)
            .map(|i| format!("e{i}"))
            .map(|t| (key(&t), t))
            .collect();
        let odd: Vec<(TextKey, String)> = (0..45)
            .map(|i| format!("o{i}"))
            .map(|t| (key(&t), t))
            .collect();
        let mut warm_shapes = 0_usize;
        for frame in 0..90_usize {
            cache.begin_frame();
            let new_text = format!("x{frame}");
            let new_key = key(&new_text);
            if let Some(slot) = cache.find(new_key, &new_text, &style) {
                let _ = cache.get(slot);
            } else {
                cache.insert(new_key, &new_text, &style, Arc::clone(&shaped));
                warm_shapes += usize::from(frame >= 30);
            }
            let active = if frame % 2 == 0 { &even } else { &odd };
            for (k, text) in active {
                if let Some(slot) = cache.find(*k, text, &style) {
                    let _ = cache.get(slot);
                } else {
                    cache.insert(*k, text, &style, Arc::clone(&shaped));
                    warm_shapes += usize::from(frame >= 30);
                }
            }
        }
        assert_eq!(
            warm_shapes, 60,
            "two-frame alternating hot set shapes only the 1 new text per frame"
        );
        assert_eq!(cache.crowded_frames, 0);

        // 99 hits + 20 misses in one frame: crowds once and preserves all 99
        // hit entries by reusing `last_inserted` in O(1).
        let mut cache = ShapeCache::new(capacity);
        let hot: Vec<(TextKey, String)> = (0..99)
            .map(|i| format!("k{i}"))
            .map(|t| (key(&t), t))
            .collect();
        for (k, text) in &hot {
            cache.insert(*k, text, &style, Arc::clone(&shaped));
        }
        cache.insert(key("fill"), "fill", &style, Arc::clone(&shaped));
        cache.begin_frame();
        for (k, text) in &hot {
            let slot = cache.find(*k, text, &style).expect("hot entry held");
            let _ = cache.get(slot);
        }
        for i in 0..20 {
            let text = format!("burst{i}");
            cache.insert(key(&text), &text, &style, Arc::clone(&shaped));
        }
        assert_eq!(cache.crowded_frames, 1, "counted crowded once");
        for (k, text) in &hot {
            assert!(
                cache.find(*k, text, &style).is_some(),
                "burst misses never evicted hit entry {text}"
            );
        }
    }

    /// Public `TextEngine::begin_frame` and `TextEngine::crowded_frames`
    /// wiring plus `ShapeCache`'s per-frame crowding transitions.
    #[test]
    fn engine_begin_frame_and_crowded_frames_work() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |text: &str| TextKey::scaled_px(text, &style, None, 1.0);
        let mut cache = ShapeCache::new(NonZeroU16::new(3).expect("nonzero"));
        assert_eq!(cache.crowded_frames(), 0);
        for text in ["a", "b", "c"] {
            cache.insert(key(text), text, &style, Arc::clone(&shaped));
        }
        assert_eq!(cache.crowded_frames(), 0, "full, not yet crowded");
        cache.insert(key("d"), "d", &style, Arc::clone(&shaped));
        assert_eq!(cache.crowded_frames(), 1);
        cache.insert(key("e"), "e", &style, Arc::clone(&shaped));
        assert_eq!(cache.crowded_frames(), 1);
        cache.begin_frame();
        for text in ["a", "b", "c", "f"] {
            if let Some(slot) = cache.find(key(text), text, &style) {
                let _ = cache.get(slot);
            } else {
                cache.insert(key(text), text, &style, Arc::clone(&shaped));
            }
        }
        assert_eq!(cache.crowded_frames(), 2);

        let mut engine = TextEngine::new(&library);
        assert_eq!(engine.crowded_frames(), 0);
        let _ = engine.shape_style("a", &style, None, 1.0);
        engine.begin_frame();
        assert_eq!(engine.crowded_frames(), 0);

        #[cfg(debug_assertions)]
        {
            let res = std::thread::spawn(move || {
                engine.begin_frame();
            })
            .join();
            assert!(
                res.is_err(),
                "begin_frame from another thread trips the debug owner check"
            );
        }
    }

    /// Misses the no-rehash timing runs, each one dropping an entry.
    const MISSES: usize = 6_000_000;
    /// An insert slower than this is listed, with the miss it fell at.
    const SLOW_NS: u32 = 20_000;

    /// The next key of the timing's run: "t1", "t2", and on, the same in
    /// every run.
    fn next_key(tick: &mut u64, text: &mut String, style: &TextStyle) -> TextKey {
        use std::fmt::Write as _;
        *tick += 1;
        text.clear();
        write!(text, "t{tick}").expect("a String");
        TextKey::scaled_px(text.as_str(), style, None, 1.0)
    }

    /// The median, 99th and 99.9th percentile and the largest of `times`.
    fn spread(times: &mut [u32]) -> [u32; 4] {
        times.sort_unstable();
        let at = |permille: usize| times[(times.len() - 1) * permille / 1_000];
        [at(500), at(990), at(999), times[times.len() - 1]]
    }

    /// The misses slow in both runs, each run's slow inserts in miss order:
    /// what the table did, where a miss slow in one run only was the
    /// machine's (a thread switched out).
    fn slow_in_both(first: &[(usize, u32)], second: &[(usize, u32)]) -> Vec<usize> {
        first
            .iter()
            .map(|&(miss, _)| miss)
            .filter(|miss| {
                second
                    .binary_search_by_key(miss, |&(other, _)| other)
                    .is_ok()
            })
            .collect()
    }

    /// Gate (a) of F-353: 6,000,000 evicting inserts in two runs of the
    /// same keys. Never rehashes, so no insert over 20 µs recurs at the
    /// same miss across both runs. Timing, so ignored: run it in release
    /// with `--ignored --nocapture`, on a quiet machine.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn a_full_cache_never_rehashes() {
        use std::time::Instant;

        const BATCH: usize = 1_024;
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let mut runs: Vec<Vec<(usize, u32)>> = Vec::new();
        let mut text = String::new();
        let mut last = None;
        for run in 1..=2 {
            let mut cache = ShapeCache::new(SHAPE_CACHE_CAPACITY);
            let mut tick = 0;
            while cache.evictions == 0 {
                let key = next_key(&mut tick, &mut text, &style);
                cache.insert(key, &text, &style, Arc::clone(&shaped));
            }
            let table = (cache.table.controls.as_ptr(), cache.table.buckets.as_ptr());
            let mut times = Vec::with_capacity(MISSES);
            let mut slow: Vec<(usize, u32)> = Vec::new();
            for miss in 0..MISSES {
                let key = next_key(&mut tick, &mut text, &style);
                let shape = Arc::clone(&shaped);
                let started = Instant::now();
                cache.insert(key, &text, &style, shape);
                let time = u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX);
                if time > SLOW_NS {
                    slow.push((miss, time));
                }
                times.push(time);
            }
            assert_eq!(
                cache.evictions,
                MISSES as u64 + 1,
                "anchor: every miss evicts"
            );
            assert_eq!(
                (cache.table.controls.as_ptr(), cache.table.buckets.as_ptr()),
                table,
                "the table is the one it was made with"
            );
            let [median, p99, p999, max] = spread(&mut times);
            println!(
                "cache: {} over 20 us in {MISSES} misses (at misses {slow:?}); insert median \
                 {median} ns, p99 {p99} ns, p99.9 {p999} ns, max {max} ns; table {} bytes \
                 (run {run})",
                slow.len(),
                size_of_val(&*cache.table.controls) + size_of_val(&*cache.table.buckets),
            );
            runs.push(slow);
            last = Some((cache, tick));
        }
        let again = slow_in_both(&runs[0], &runs[1]);
        assert!(
            again.is_empty(),
            "no insert is slow at the same miss in both runs: {again:?}"
        );
        let (mut cache, mut tick) = last.expect("two runs");

        let mut per_insert = Vec::with_capacity(1_000);
        for _ in 0..1_000 {
            let batch: Vec<(TextKey, String)> = (0..BATCH)
                .map(|_| (next_key(&mut tick, &mut text, &style), text.clone()))
                .collect();
            let started = Instant::now();
            for (key, text) in &batch {
                cache.insert(*key, text, &style, Arc::clone(&shaped));
            }
            per_insert.push(started.elapsed().as_nanos() as f64 / BATCH as f64);
        }
        per_insert.sort_by(f64::total_cmp);
        println!(
            "cache: an insert in batches of {BATCH}: {:.1} ns median, {:.1} ns p99 \
             (1,000 batches)",
            per_insert[500], per_insert[990],
        );
    }

    /// Deterministic non-ignored invariant check (F-353 R1): pins linear
    /// probe length, singleton-remove fast-path share, steady multi-frame
    /// stale-tier scan steps (`<= 2` words/eviction), and worst-case
    /// high-occupancy stale scans (single stale slot right behind `hand`)
    /// at both 10,000 and 65,535 entries for `stale_ins` and `stale_hit`.
    #[test]
    fn scan_and_probe_step_bounds_hold() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let mut cache = ShapeCache::new(SHAPE_CACHE_CAPACITY);
        let (mut tick, mut text) = (0_u64, String::new());
        for idx in 0..usize::from(SHAPE_CACHE_CAPACITY.get()) {
            if idx.is_multiple_of(10) {
                cache.begin_frame();
            }
            let key = next_key(&mut tick, &mut text, &style);
            cache.insert(key, &text, &style, Arc::clone(&shaped));
        }
        // Probe length and singleton-run share on a full 10,000-entry table.
        let mask = cache.table.mask();
        let (mut total_probe, mut max_probe, mut singletons) = (0_usize, 0_usize, 0_usize);
        for (slot, entry) in cache.entries.iter().enumerate() {
            let tag = tag_of(&entry.key);
            let base = tag as usize & mask;
            if cache.table.controls[(base + 1) & mask] == ShapeTable::EMPTY {
                singletons += 1;
            }
            let mut steps = 1_usize;
            let mut at = base;
            while cache.table.buckets[at].slot as usize != slot {
                at = (at + 1) & mask;
                steps += 1;
            }
            total_probe += steps;
            max_probe = max_probe.max(steps);
        }
        assert!(
            total_probe * 10 < cache.entries.len() * 13,
            "average probe length {:.2} >= 1.3",
            total_probe as f64 / cache.entries.len() as f64
        );
        assert!(max_probe < 24, "max probe length {max_probe} >= 24");
        assert!(
            singletons * 100 > cache.entries.len() * 70,
            "singleton runs {singletons}/{}",
            cache.entries.len()
        );

        // Multi-frame steady misses (begin_frame every 10 misses): zero crowding,
        // every eviction hits Tier 1 (`stale_ins`) in <= 2 words on average.
        cache.scan_word_steps.set(0);
        for miss in 0_usize..2_000 {
            if miss.is_multiple_of(10) {
                cache.begin_frame();
            }
            let key = next_key(&mut tick, &mut text, &style);
            cache.insert(key, &text, &style, Arc::clone(&shaped));
        }
        assert_eq!(cache.crowded_frames, 0, "multi-frame misses never crowd");
        let steady_words = cache.scan_word_steps.get();
        assert!(
            steady_words > 0 && steady_words <= 4_000,
            "steady multi-frame stale scan used {steady_words} words for 2,000 evictions"
        );

        // Worst-case high-occupancy stale scan (both 10,000 and 65,535 entries):
        // 1 stale slot placed immediately behind `hand` (`hand = stale + 1`).
        for capacity in [SHAPE_CACHE_CAPACITY, NonZeroU16::MAX] {
            let cap = u32::from(capacity.get());
            let mut c = ShapeCache::new(capacity);
            for _ in 0..cap {
                let key = next_key(&mut tick, &mut text, &style);
                c.insert(key, &text, &style, Arc::clone(&shaped));
            }
            // Advance 2 active frames hitting slots 1..cap so slot 0 is stale_ins.
            for _ in 0..2 {
                c.begin_frame();
                for slot in 1..cap {
                    let _ = c.get(Slot(slot));
                }
            }
            c.hand = 1;
            c.scan_word_steps.set(0);
            let key = next_key(&mut tick, &mut text, &style);
            let evicted = c.insert(key, &text, &style, Arc::clone(&shaped));
            let words_ins = c.scan_word_steps.get();
            assert_eq!(evicted, Slot(0), "cap {cap}: found sole stale_ins slot 0");
            assert_eq!(
                c.crowded_frames, 0,
                "cap {cap}: stale_ins scan never crowds"
            );
            let max_words = (cap as u64).div_ceil(8) + 1;
            assert!(
                words_ins <= max_words,
                "cap {cap}: stale_ins scan took {words_ins} > {max_words} words"
            );

            // Now mark slot 0 hit on this frame, then advance 2 frames hitting
            // 1..cap so slot 0 is the sole `stale_hit` slot right behind hand=1.
            let _ = c.get(Slot(0));
            for _ in 0..2 {
                c.begin_frame();
                for slot in 1..cap {
                    let _ = c.get(Slot(slot));
                }
            }
            c.hand = 1;
            c.scan_word_steps.set(0);
            let key2 = next_key(&mut tick, &mut text, &style);
            let evicted2 = c.insert(key2, &text, &style, Arc::clone(&shaped));
            let words_hit = c.scan_word_steps.get();
            assert_eq!(evicted2, Slot(0), "cap {cap}: found sole stale_hit slot 0");
            assert_eq!(
                c.crowded_frames, 0,
                "cap {cap}: stale_hit scan never crowds"
            );
            assert!(
                words_hit <= max_words * 2 + 1,
                "cap {cap}: stale_hit scan took {words_hit} words"
            );
        }
    }

    /// Gate (a) multi-frame companion (F-353 R1): 6,000,000 evicting inserts
    /// in two runs calling `begin_frame()` every 10 misses, so every eviction
    /// executes the stale-tier SWAR scan with `crowded_frames == 0`, 0 rehashes,
    /// and 0 recurring `> 20 us` spikes across runs.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn a_full_cache_never_rehashes_multi_frame() {
        use std::time::Instant;

        const FRAME_EVERY: usize = 10;
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let mut runs: Vec<Vec<(usize, u32)>> = Vec::new();
        let mut text = String::new();
        for run in 1..=2 {
            let mut cache = ShapeCache::new(SHAPE_CACHE_CAPACITY);
            let mut tick = 0;
            for idx in 0..usize::from(SHAPE_CACHE_CAPACITY.get()) {
                if idx.is_multiple_of(FRAME_EVERY) {
                    cache.begin_frame();
                }
                let key = next_key(&mut tick, &mut text, &style);
                cache.insert(key, &text, &style, Arc::clone(&shaped));
            }
            let table = (cache.table.controls.as_ptr(), cache.table.buckets.as_ptr());
            let mut times = Vec::with_capacity(MISSES);
            let mut slow: Vec<(usize, u32)> = Vec::new();
            for miss in 0..MISSES {
                if miss.is_multiple_of(FRAME_EVERY) {
                    cache.begin_frame();
                }
                let key = next_key(&mut tick, &mut text, &style);
                let shape = Arc::clone(&shaped);
                let started = Instant::now();
                cache.insert(key, &text, &style, shape);
                let time = u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX);
                if time > SLOW_NS {
                    slow.push((miss, time));
                }
                times.push(time);
            }
            assert_eq!(cache.evictions, MISSES as u64);
            assert_eq!(
                cache.crowded_frames, 0,
                "multi-frame 6M run must never enter crowded mode"
            );
            assert_eq!(
                (cache.table.controls.as_ptr(), cache.table.buckets.as_ptr()),
                table
            );
            let [median, p99, p999, max] = spread(&mut times);
            println!(
                "cache (begin_frame every {FRAME_EVERY}): {} over 20 us in {MISSES} misses \
                 (at misses {slow:?}); insert median {median} ns, p99 {p99} ns, p99.9 {p999} ns, \
                 max {max} ns; crowded {} (run {run})",
                slow.len(),
                cache.crowded_frames,
            );
            runs.push(slow);
        }
        let again = slow_in_both(&runs[0], &runs[1]);
        assert!(
            again.is_empty(),
            "no multi-frame insert is slow at the same miss in both runs: {again:?}"
        );
    }

    /// Worst-case high-occupancy stale-tier insert latency (F-353 R1 + Proposal):
    /// hits `capacity - 1` entries each frame with the single stale slot right
    /// behind `hand`, forcing a full-array scan at both 10,000 and 65,535
    /// entries for both `stale_ins` and `stale_hit`. Timing, so ignored.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn a_stale_scan_insert_at_high_occupancy() {
        use std::time::Instant;

        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        for capacity in [SHAPE_CACHE_CAPACITY, NonZeroU16::MAX] {
            let held = u32::from(capacity.get());
            for (kind, mark_victim_hit) in [("stale_ins", false), ("stale_hit", true)] {
                let mut cache = ShapeCache::new(capacity);
                let (mut tick, mut text) = (0_u64, String::new());
                for _ in 0..held {
                    let key = next_key(&mut tick, &mut text, &style);
                    cache.insert(key, &text, &style, Arc::clone(&shaped));
                }
                let mut times = Vec::with_capacity(101);
                for _ in 0..101 {
                    if mark_victim_hit {
                        let _ = cache.get(Slot(0));
                    }
                    // Age slot 0 past prev_frame while keeping slots 1..held hot.
                    for _ in 0..2 {
                        cache.begin_frame();
                        for slot in 1..held {
                            let _ = cache.get(Slot(slot));
                        }
                    }
                    cache.hand = 1;
                    let key = next_key(&mut tick, &mut text, &style);
                    let shape = Arc::clone(&shaped);
                    let started = Instant::now();
                    let evicted = cache.insert(key, &text, &style, shape);
                    times.push(u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX));
                    assert_eq!(evicted, Slot(0));
                }
                assert_eq!(cache.crowded_frames, 0, "stale scan never crowds");
                let [p50, p99, _, max] = spread(&mut times);
                println!(
                    "stale-scan insert ({kind}, {held} entries, worst-case behind hand): \
                     fastest {} ns, p50 {p50} ns, p99 {p99} ns, max {max} ns (101 inserts)",
                    times[0],
                );
            }
        }
    }

    /// What a miss's insert costs in a crowded frame: every entry hit this
    /// frame, so the counters enter crowded mode in O(1) without scanning,
    /// at the engine's capacity (10,000) and at the limit (65,535). Timing,
    /// so ignored: run it in release with `--ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn an_insert_in_a_crowded_frame() {
        use std::time::Instant;

        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        for capacity in [SHAPE_CACHE_CAPACITY, NonZeroU16::MAX] {
            let held = u32::from(capacity.get());
            let mut cache = ShapeCache::new(capacity);
            let (mut tick, mut text) = (0, String::new());
            while cache.evictions == 0 {
                let key = next_key(&mut tick, &mut text, &style);
                cache.insert(key, &text, &style, Arc::clone(&shaped));
            }
            cache.crowded_frames = 0;
            let (mut turns, mut next) = (Vec::with_capacity(101), Vec::with_capacity(101));
            for frame in 0..101 {
                cache.begin_frame();
                for slot in 0..held {
                    let _ = cache.get(Slot(slot));
                }
                for times in [&mut turns, &mut next] {
                    let key = next_key(&mut tick, &mut text, &style);
                    let shape = Arc::clone(&shaped);
                    let started = Instant::now();
                    cache.insert(key, &text, &style, shape);
                    times.push(u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX));
                }
                assert_eq!(
                    cache.crowded_frames,
                    frame + 1,
                    "anchor: the frame counted as crowded"
                );
            }
            for (what, times) in [("the turn", &mut turns), ("the next", &mut next)] {
                times.sort_unstable();
                println!(
                    "an insert in a crowded frame, {what}, {held} entries: fastest {} ns, \
                     median {} ns, slowest {} ns (101 inserts)",
                    times[0], times[50], times[100],
                );
            }
        }
    }

    /// The control for [`a_full_cache_never_rehashes`]: F-354's hashbrown
    /// table (room for 1x), which rehashes every ~218,000 misses at the
    /// same misses in both runs. Timing, so ignored: run it in release with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn the_control_rehashes() {
        use std::time::Instant;

        use hashbrown::HashTable;

        fn replace(
            table: &mut HashTable<u32>,
            keys: &mut [TextKey],
            oldest: &mut usize,
            key: TextKey,
        ) {
            let slot = *oldest;
            table
                .find_entry(keys[slot].lane_hash(), |&held| held as usize == slot)
                .expect("every key is in the table")
                .remove();
            keys[slot] = key;
            table.insert_unique(key.lane_hash(), slot as u32, |&held| {
                keys[held as usize].lane_hash()
            });
            *oldest = (slot + 1) % keys.len();
        }

        let style = TextStyle::default();
        let entries = usize::from(SHAPE_CACHE_CAPACITY.get());
        let mut runs: Vec<Vec<(usize, u32)>> = Vec::new();
        let mut rehash_misses: Vec<usize> = Vec::new();
        let mut text = String::new();
        for run in 1..=2 {
            let mut tick = 0;
            let mut table: HashTable<u32> = HashTable::with_capacity(entries);
            let mut keys: Vec<TextKey> = Vec::with_capacity(entries);
            for slot in 0..entries {
                let key = next_key(&mut tick, &mut text, &style);
                keys.push(key);
                table.insert_unique(key.lane_hash(), slot as u32, |&held| {
                    keys[held as usize].lane_hash()
                });
            }
            let mut oldest = 0;
            let key = next_key(&mut tick, &mut text, &style);
            replace(&mut table, &mut keys, &mut oldest, key);
            let start_bytes = table.allocation_size();
            let mut times = Vec::with_capacity(MISSES);
            let mut slow: Vec<(usize, u32)> = Vec::new();
            let mut rehashes: Vec<(usize, u32)> = Vec::new();
            for miss in 0..MISSES {
                let key = next_key(&mut tick, &mut text, &style);
                let room = table.capacity();
                let started = Instant::now();
                replace(&mut table, &mut keys, &mut oldest, key);
                let time = u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX);
                if table.capacity() > room + 1 {
                    rehashes.push((miss, time));
                }
                if time > SLOW_NS {
                    slow.push((miss, time));
                }
                times.push(time);
            }
            assert!(!rehashes.is_empty(), "anchor: the control rehashes");
            assert!(
                rehashes.iter().any(|&(_, time)| time > SLOW_NS),
                "anchor: the timing sees a rehash over 20 us: {rehashes:?}"
            );
            let gaps: Vec<usize> = rehashes
                .windows(2)
                .map(|pair| pair[1].0 - pair[0].0)
                .collect();
            let gap = gaps.iter().sum::<usize>() / gaps.len().max(1);
            let [median, p99, p999, max] = spread(&mut times);
            println!(
                "control (hashbrown, room for 1x): {} rehashes (first at miss {:?}, every {gap} \
                 after), {} over 20 us (at misses {slow:?}); insert median {median} ns, p99 {p99} \
                 ns, p99.9 {p999} ns, max {max} ns; table {start_bytes} -> {} bytes; rehashing \
                 inserts (ns): {:?} (run {run})",
                rehashes.len(),
                rehashes.first().map(|&(miss, _)| miss),
                slow.len(),
                table.allocation_size(),
                rehashes.iter().map(|&(_, time)| time).collect::<Vec<_>>(),
            );
            runs.push(slow);
            rehash_misses = rehashes.iter().map(|&(miss, _)| miss).collect();
        }
        let again = slow_in_both(&runs[0], &runs[1]);
        assert!(
            again.iter().any(|miss| rehash_misses.contains(miss)),
            "anchor: the check that passes the cache sees the control's rehashes, slow at \
             the same misses in both runs: {again:?} slow in both, rehashes at {rehash_misses:?}"
        );
        println!("control: slow at the same miss in both runs: {again:?}");
    }

    /// F-381: slot generations start at 1, increment on in-place replacement
    /// and eviction overwrite, wrap cleanly from `u32::MAX` to `1` (never 0),
    /// and reject stale handles at both small capacity and the 65,535 limit.
    #[test]
    fn shape_handle_generation_bumps_on_eviction_replace_and_wraps_past_zero() {
        let library = tuffy();
        let style = TextStyle::default();
        let prefix = StyleKeyPrefix::for_style(&style, 1.0);
        let dummy = Arc::new(fresh(&library, "TEMP", &style, 1.0, None));
        let key_of = |text: &str| TextKey::scaled_px(text, &style, None, 1.0);

        let mut cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let s0 = cache.insert(key_of("one"), "one", &style, Arc::clone(&dummy));
        let (h0, _) = cache.handle_and_shaped(s0);
        assert_eq!(h0.slot, 0);
        assert_eq!(h0.generation, NonZeroU32::MIN);
        assert!(cache.matches_handle(h0, &prefix, WidthKey::Unbounded, "one", &style));
        assert!(cache.resolve_handle(h0).is_some());

        // In-place replacement of the same key (same byte length, simulated
        // hash collision) bumps generation so `h0` goes stale.
        let s0_rep = cache.insert(key_of("one"), "uno", &style, Arc::clone(&dummy));
        assert_eq!(s0_rep, s0);
        let (h0_rep, _) = cache.handle_and_shaped(s0_rep);
        assert_eq!(h0_rep.slot, 0);
        assert_eq!(h0_rep.generation.get(), 2);
        assert!(cache.resolve_handle(h0).is_none(), "old handle rejected");
        assert!(!cache.matches_handle(h0, &prefix, WidthKey::Unbounded, "uno", &style));
        assert!(cache.matches_handle(h0_rep, &prefix, WidthKey::Unbounded, "uno", &style));

        // Force wrap past u32::MAX on eviction of slot 0.
        let _s1 = cache.insert(key_of("two"), "two", &style, Arc::clone(&dummy));
        cache.begin_frame();
        let _ = cache.get(Slot(1)); // keep slot 1 warm so slot 0 evicts
        cache.entries[0].generation = NonZeroU32::MAX;
        let h_max = ShapeHandle::new(0, NonZeroU32::MAX, cache.engine_tag);
        assert!(cache.resolve_handle(h_max).is_some());
        // Cross-engine tag mismatch rejects immediately even at the same slot & generation.
        let foreign_tag = ShapeHandle::new(0, NonZeroU32::MAX, cache.engine_tag.wrapping_add(1));
        assert!(
            cache.resolve_handle(foreign_tag).is_none(),
            "cross-engine tag must reject in resolve_handle"
        );
        assert!(
            !cache.matches_handle(foreign_tag, &prefix, WidthKey::Unbounded, "uno", &style),
            "cross-engine tag must reject in matches_handle even when text/style match"
        );
        cache.begin_frame();
        let _ = cache.get(Slot(1));
        cache.begin_frame();
        let _ = cache.get(Slot(1));
        let s_evict = cache.insert(key_of("three"), "three", &style, Arc::clone(&dummy));
        assert_eq!(s_evict, Slot(0), "slot 0 evicted");
        let (h_wrap, _) = cache.handle_and_shaped(s_evict);
        assert_eq!(
            h_wrap.generation,
            NonZeroU32::MIN,
            "generation wraps u32::MAX -> 1, never 0"
        );
        assert!(
            cache.resolve_handle(h_max).is_none(),
            "u32::MAX handle now stale"
        );
        assert!(cache.matches_handle(h_wrap, &prefix, WidthKey::Unbounded, "three", &style));

        // Full 65,535-entry limit: slot 65,534 handle works and rejects after eviction.
        let mut max_cache = ShapeCache::new(NonZeroU16::MAX);
        let cap = usize::from(NonZeroU16::MAX.get());
        let mut last_handle = None;
        for i in 0..cap {
            let text = format!("k{i}");
            let slot = max_cache.insert(key_of(&text), &text, &style, Arc::clone(&dummy));
            if i == cap - 1 {
                last_handle = Some((text, max_cache.handle_and_shaped(slot).0));
            }
        }
        let (last_text, last_h) = last_handle.expect("last handle");
        assert_eq!(last_h.slot, u16::MAX - 1);
        assert!(max_cache.matches_handle(last_h, &prefix, WidthKey::Unbounded, &last_text, &style));
        // Evict one entry from the full 65,535-slot cache and confirm its old handle goes stale.
        let old_h0 = max_cache.handle_and_shaped(Slot(0)).0;
        max_cache.begin_frame();
        let evicted_slot =
            max_cache.insert(key_of("overflow"), "overflow", &style, Arc::clone(&dummy));
        assert_eq!(evicted_slot, Slot(0));
        assert!(max_cache.resolve_handle(old_h0).is_none());
        let (new_h0, _) = max_cache.handle_and_shaped(evicted_slot);
        assert_ne!(new_h0, old_h0);
        assert!(max_cache.matches_handle(new_h0, &prefix, WidthKey::Unbounded, "overflow", &style));
    }

    #[test]
    fn bytes_eq_fast_matches_slice_eq_across_all_lengths_and_positions() {
        assert!(bytes_eq_fast(b"", b""));
        assert!(!bytes_eq_fast(b"", b"a"));
        for len in 1..=32 {
            let base: Vec<u8> = (0..len).map(|i| b'a' + (i as u8 % 26)).collect();
            assert!(bytes_eq_fast(&base, &base), "equal len={len}");
            assert!(!bytes_eq_fast(&base, &base[..len - 1]), "shorter len={len}");
            for pos in 0..len {
                let mut mutated = base.clone();
                mutated[pos] ^= 0x01;
                assert!(
                    !bytes_eq_fast(&base, &mutated),
                    "single-bit flip at pos={pos} of len={len}"
                );
            }
        }
    }

    /// A cache of `room` slots holding `t0..` each `Arc` of one shape, and
    /// the keys of `t{index}`.
    fn pin_cache(room: u16) -> (ShapeCache, TextStyle, Arc<ShapedText>) {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        (
            ShapeCache::new(NonZeroU16::new(room).expect("nonzero")),
            style,
            shaped,
        )
    }

    fn pin_key(style: &TextStyle, text: &str) -> TextKey {
        TextKey::scaled_px(text, style, None, 1.0)
    }

    /// Look `text` up, inserting it on a miss: its slot.
    fn ask(
        cache: &mut ShapeCache,
        style: &TextStyle,
        shaped: &Arc<ShapedText>,
        text: &str,
    ) -> Slot {
        let key = pin_key(style, text);
        if let Some(slot) = cache.find(key, text, style) {
            cache.touch(slot);
            slot
        } else {
            cache.insert(key, text, style, Arc::clone(shaped))
        }
    }

    /// A pinned shape outlives a cache filled twice over by other texts
    /// across many frames: same slot, same generation (its handle still
    /// matches), while one inserted beside it and never asked again is
    /// dropped. Released, it is dropped as any hit shape is.
    #[test]
    fn a_pinned_shape_outlives_a_cache_filled_twice_over() {
        let (mut cache, style, shaped) = pin_cache(32);
        let kept = ask(&mut cache, &style, &shaped, "kept");
        let gone = ask(&mut cache, &style, &shaped, "gone");
        let (handle, _) = cache.handle_and_shaped(kept);
        assert!(cache.pin(kept));
        assert_eq!(cache.pinned(), 1);
        for frame in 0..40 {
            cache.begin_frame();
            for at in 0..2 {
                ask(&mut cache, &style, &shaped, &format!("t{frame}-{at}"));
            }
            let _ = cache.keys();
        }
        assert!(cache.evictions > 32, "anchor: the cache churned");
        assert_eq!(cache.slot_of(pin_key(&style, "kept")), Some(kept.0));
        let prefix = StyleKeyPrefix::for_style(&style, 1.0);
        assert!(cache.matches_handle(handle, &prefix, WidthKey::Unbounded, "kept", &style));
        assert_eq!(
            cache.slot_of(pin_key(&style, "gone")),
            None,
            "{gone:?} dropped"
        );
        cache.unpin(kept);
        assert_eq!(cache.pinned(), 0);
        // Texts hit again the frame after they came, so no stale insert is
        // left to go first (the clock keeps a hit shape while one is).
        for frame in 0..40 {
            cache.begin_frame();
            for at in 0..2 {
                ask(&mut cache, &style, &shaped, &format!("u{frame}-{at}"));
                if frame > 0 {
                    ask(&mut cache, &style, &shaped, &format!("u{}-{at}", frame - 1));
                }
            }
        }
        assert_eq!(
            cache.slot_of(pin_key(&style, "kept")),
            None,
            "released: dropped"
        );
    }

    /// Pins hold at most a sixteenth of the slots: the next distinct slot
    /// is refused and counted, and its shape is still served; a second pin
    /// of a held slot is a count, not a slot. A cache under sixteen slots
    /// refuses every pin and allocates no counts.
    #[test]
    fn the_pin_cap_counts_distinct_slots() {
        let (mut cache, style, shaped) = pin_cache(32);
        assert_eq!(cache.pin_cap(), 2);
        let slots: Vec<Slot> = (0..3)
            .map(|at| ask(&mut cache, &style, &shaped, &format!("p{at}")))
            .collect();
        assert!(cache.pin(slots[0]) && cache.pin(slots[0]) && cache.pin(slots[1]));
        assert_eq!((cache.pinned(), cache.pins_refused()), (2, 0));
        assert!(!cache.pin(slots[2]), "a third distinct slot");
        assert_eq!((cache.pinned(), cache.pins_refused()), (2, 1));
        assert_eq!(
            cache.find(pin_key(&style, "p2"), "p2", &style),
            Some(slots[2])
        );
        cache.unpin(slots[0]);
        assert_eq!(cache.pinned(), 2, "slot 0 still holds one count");
        cache.unpin(slots[0]);
        assert!(cache.pin(slots[2]), "room again");

        let (mut small, style, shaped) = pin_cache(15);
        let slot = ask(&mut small, &style, &shaped, "x");
        assert!(!small.pin(slot));
        assert_eq!(small.pins_refused(), 1);
        assert!(small.pins.is_empty(), "no counts allocated");
    }

    /// The pinned slot is the oldest stale hit, alone in its class (the
    /// floor's): the insert rescues it and drops a slot of the previous
    /// frame, with every counter exact.
    #[test]
    fn a_pinned_oldest_stale_hit_is_stepped_past() {
        let (mut cache, style, shaped) = pin_cache(16);
        let texts: Vec<String> = (0..16).map(|at| format!("s{at}")).collect();
        for text in &texts {
            ask(&mut cache, &style, &shaped, text);
        }
        cache.begin_frame();
        let pinned = ask(&mut cache, &style, &shaped, &texts[0]);
        assert!(cache.pin(pinned));
        cache.begin_frame();
        for text in &texts[1..] {
            ask(&mut cache, &style, &shaped, text);
        }
        cache.begin_frame();
        assert_eq!(cache.stale_hit, 1, "anchor: the pinned slot alone is stale");
        let slot = ask(&mut cache, &style, &shaped, "new");
        assert_ne!(slot, pinned);
        assert_eq!(cache.slot_of(pin_key(&style, &texts[0])), Some(pinned.0));
        assert!(cache.visited(pinned.0), "rescued: hit this frame");
        let _ = cache.keys();
    }

    /// A crowded frame (every slot hit) whose last insert was pinned: the
    /// O(1) fallbacks step past it, and past a pinned hand.
    #[test]
    fn a_crowded_frame_steps_past_a_pinned_last_insert_and_hand() {
        let (mut cache, style, shaped) = pin_cache(16);
        for at in 0..16 {
            ask(&mut cache, &style, &shaped, &format!("c{at}"));
        }
        cache.begin_frame();
        let last = ask(&mut cache, &style, &shaped, "c-last");
        assert!(cache.pin(last));
        for at in 0..16 {
            if let Some(slot) = cache.find(
                pin_key(&style, &format!("c{at}")),
                &format!("c{at}"),
                &style,
            ) {
                cache.touch(slot);
            }
        }
        cache.hand = last.0;
        let slot = ask(&mut cache, &style, &shaped, "c-more");
        assert_ne!(slot, last);
        assert!(cache.crowded, "anchor: crowded");
        assert_eq!(cache.slot_of(pin_key(&style, "c-last")), Some(last.0));
        let _ = cache.keys();
    }

    /// One rescue marks every pinned slot, not only the one offered: two
    /// pinned stale hits, and the first eviction rescues both at once.
    #[test]
    fn a_rescue_marks_every_pinned_slot_at_once() {
        let (mut cache, style, shaped) = pin_cache(32);
        let texts: Vec<String> = (0..32).map(|at| format!("s{at}")).collect();
        for text in &texts {
            ask(&mut cache, &style, &shaped, text);
        }
        cache.begin_frame();
        for text in &texts[..2] {
            let slot = ask(&mut cache, &style, &shaped, text);
            assert!(cache.pin(slot));
        }
        cache.begin_frame();
        for text in &texts[2..] {
            ask(&mut cache, &style, &shaped, text);
        }
        cache.begin_frame();
        assert_eq!(
            cache.stale_hit, 2,
            "anchor: the two pinned slots alone are stale"
        );
        ask(&mut cache, &style, &shaped, "new");
        assert_eq!(cache.rescues, (1, 2), "one rescue, both marked");
        let _ = cache.keys();
    }

    /// Two pinned slots side by side at a crowded frame's hand (every slot
    /// hit): the hand's fallback offers the first, the rescue marks nothing
    /// new, and the pick after it, the second, is stepped past too.
    #[test]
    fn two_pinned_slots_at_a_crowded_hand_are_both_stepped_past() {
        let (mut cache, style, shaped) = pin_cache(32);
        let slots: Vec<Slot> = (0..32)
            .map(|at| ask(&mut cache, &style, &shaped, &format!("c{at}")))
            .collect();
        assert_eq!(slots[1].0, slots[0].0 + 1, "anchor: side by side");
        cache.begin_frame();
        for at in 0..32 {
            ask(&mut cache, &style, &shaped, &format!("c{at}"));
        }
        assert!(cache.pin(slots[0]) && cache.pin(slots[1]));
        cache.hand = slots[0].0;
        let slot = ask(&mut cache, &style, &shaped, "c-more");
        assert!(cache.crowded, "anchor: crowded");
        assert!(slot != slots[0] && slot != slots[1], "{slot:?}");
        for (at, slot) in slots.iter().enumerate().take(2) {
            assert_eq!(
                cache.slot_of(pin_key(&style, &format!("c{at}"))),
                Some(slot.0)
            );
        }
        let _ = cache.keys();
    }

    /// Random asks, pins and releases over several hundred frames (past the
    /// clock's wrap) in rooms of 16, 33 and 130: no pinned slot is ever
    /// dropped, every counter stays exact, and every insert ends.
    #[test]
    fn pins_never_drop_and_keep_the_counters_exact() {
        for room in [16_u16, 33, 130] {
            let (mut cache, style, shaped) = pin_cache(room);
            let mut held: Vec<(String, Slot)> = Vec::new();
            let mut rescues = 0;
            let mut seed = 0x9e37_79b9_u32;
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                seed >> 8
            };
            for frame in 0..400 {
                cache.begin_frame();
                for _ in 0..=(next() % (u32::from(room) / 2)) {
                    let text = format!("r{}", next() % (u32::from(room) * 3));
                    let slot = ask(&mut cache, &style, &shaped, &text);
                    match next() % 8 {
                        0 if !held.iter().any(|(t, _)| *t == text) => {
                            if cache.pin(slot) {
                                held.push((text, slot));
                            }
                        }
                        1 if !held.is_empty() => {
                            let (_, slot) = held.swap_remove(next() as usize % held.len());
                            cache.unpin(slot);
                        }
                        _ => {}
                    }
                    for (text, slot) in &held {
                        assert_eq!(
                            cache.slot_of(pin_key(&style, text)),
                            Some(slot.0),
                            "room {room} frame {frame}: {text} pinned"
                        );
                    }
                }
                let _ = cache.keys();
                assert_eq!(cache.pinned(), held.len());
                assert!(cache.pinned() <= cache.pin_cap());
                for (place, &slot) in cache.pinned.iter().enumerate() {
                    assert_eq!(usize::from(cache.pin_at[usize::from(slot)]), place);
                }
                assert!(
                    cache.rescues.0 - rescues <= 1,
                    "room {room} frame {frame}: one rescue a frame"
                );
                rescues = cache.rescues.0;
            }
            assert!(cache.evictions > 400, "anchor: room {room} churned");
        }
    }

    /// A crowded frame whose hand stops on pinned slots again and again
    /// after its rescue: one rescue, and the pinned shapes stay.
    #[test]
    fn a_crowded_frame_rescues_once() {
        let (mut cache, style, shaped) = pin_cache(32);
        let slots: Vec<Slot> = (0..32)
            .map(|at| ask(&mut cache, &style, &shaped, &format!("c{at}")))
            .collect();
        assert!(cache.pin(slots[5]) && cache.pin(slots[20]));
        cache.begin_frame();
        for at in 0..32 {
            ask(&mut cache, &style, &shaped, &format!("c{at}"));
        }
        let before = cache.rescues;
        for at in 0..64 {
            let text = format!("n{at}");
            ask(&mut cache, &style, &shaped, &text);
            ask(&mut cache, &style, &shaped, &text);
        }
        assert!(cache.crowded, "anchor: crowded");
        assert!(cache.evictions >= 64, "anchor: the hand went round");
        assert_eq!(cache.rescues.0 - before.0, 1, "one rescue");
        assert!(cache.slot_of(pin_key(&style, "c5")).is_some());
        assert!(cache.slot_of(pin_key(&style, "c20")).is_some());
        let _ = cache.keys();
    }

    /// The crowded tier's `last_inserted` branch offers a pinned slot not
    /// hit (the hand on a hit slot elsewhere): stepped past, kept.
    #[test]
    fn a_pinned_last_insert_offered_by_its_own_branch_is_kept() {
        let (mut cache, style, shaped) = pin_cache(16);
        for at in 0..16 {
            ask(&mut cache, &style, &shaped, &format!("s{at}"));
        }
        cache.begin_frame();
        let x = ask(&mut cache, &style, &shaped, "x");
        assert!(cache.pin(x));
        for at in 0..16 {
            let text = format!("s{at}");
            if let Some(slot) = cache.find(pin_key(&style, &text), &text, &style) {
                cache.touch(slot);
            }
        }
        assert_ne!(cache.hand, x.0, "anchor: hand elsewhere");
        assert_eq!(cache.last_inserted, x.0, "anchor: x last inserted");
        assert!(!cache.visited(x.0), "anchor: x not hit");
        let slot = ask(&mut cache, &style, &shaped, "y");
        assert_ne!(slot, x);
        assert!(cache.crowded, "anchor: crowded");
        assert_eq!(cache.slot_of(pin_key(&style, "x")), Some(x.0));
        let _ = cache.keys();
    }

    /// A slot rewritten in place by its own key keeps its pins; the old
    /// handle's slot releases them.
    #[test]
    fn a_rewritten_slot_keeps_its_pin() {
        let (mut cache, style, shaped) = pin_cache(32);
        let slot = ask(&mut cache, &style, &shaped, "w");
        let (old, _) = cache.handle_and_shaped(slot);
        assert!(cache.pin(slot));
        let again = cache.insert(pin_key(&style, "w"), "w", &style, Arc::clone(&shaped));
        assert_eq!(again, slot, "anchor: rewritten in place");
        assert!(
            cache.slot_of_live_handle(old, true).is_none(),
            "anchor: a new generation"
        );
        assert_eq!(cache.pinned(), 1);
        let held = cache.slot_of_live_handle(old, false).expect("the slot");
        cache.unpin(held);
        assert_eq!(cache.pinned(), 0);
    }

    /// The engine pins by a live handle of its own: another engine's pins
    /// nothing; its own pins and releases one count.
    #[test]
    fn the_engine_pins_by_its_own_live_handle() {
        let library = tuffy();
        let mut a = TextEngine::new(&library);
        let mut b = TextEngine::new(&library);
        let (id_a, id_b) = (
            a.style(&TextStyle::default()),
            b.style(&TextStyle::default()),
        );
        let ha = a
            .shape_with_handle("x", id_a, None, 1.0, None)
            .map(|(h, _)| h)
            .unwrap();
        let hb = b
            .shape_with_handle("x", id_b, None, 1.0, None)
            .map(|(h, _)| h)
            .unwrap();
        assert!(!a.pin(hb), "another engine's handle");
        assert!(a.pin(ha));
        assert_eq!((a.pinned(), b.pinned()), (1, 0));
        a.unpin(ha);
        assert_eq!(a.pinned(), 0);
    }

    /// The engine's cache, its cap pinned with the oldest stale hits, and
    /// a resize-like churn of 10 new shapes a frame for 3,000 frames (past
    /// the clock's wraps): a rescue runs at most once a frame and marks at
    /// most the cap, and the pinned shapes all stay.
    #[test]
    fn a_rescue_runs_at_most_once_a_frame_and_marks_at_most_the_cap() {
        let (mut cache, style, shaped) = pin_cache(SHAPE_CACHE_CAPACITY.get());
        let cap = cache.pin_cap();
        let mut pinned = Vec::new();
        for at in 0..cap {
            let text = format!("pin{at}");
            let slot = ask(&mut cache, &style, &shaped, &text);
            assert!(cache.pin(slot));
            pinned.push((text, slot));
        }
        let mut last = cache.rescues;
        let mut rescued_frames = 0;
        for frame in 0..3_000 {
            cache.begin_frame();
            for at in 0..10 {
                ask(&mut cache, &style, &shaped, &format!("f{frame}-{at}"));
            }
            let (runs, marks) = (cache.rescues.0 - last.0, cache.rescues.1 - last.1);
            assert!(
                runs <= 1 && marks <= cap as u64,
                "frame {frame}: {runs} runs, {marks} marks"
            );
            rescued_frames += usize::from(runs == 1);
            last = cache.rescues;
        }
        assert!(cache.evictions > 20_000, "anchor: churned");
        assert!(
            rescued_frames > 0,
            "anchor: eviction reached the pinned slots"
        );
        for (text, slot) in &pinned {
            assert_eq!(cache.slot_of(pin_key(&style, text)), Some(slot.0));
        }
        let _ = cache.keys();
    }

    /// Release-build timing of the worst insert with the cap pinned (run
    /// with `cargo test --release -p kui-text -- --ignored rescue_timing
    /// --nocapture`): prints the slowest insert, the rescue's, against the
    /// slowest with no pin.
    #[test]
    #[ignore = "a timing read, run by hand in release"]
    fn rescue_timing() {
        for pins in [false, true] {
            let (mut cache, style, shaped) = pin_cache(SHAPE_CACHE_CAPACITY.get());
            if pins {
                for at in 0..cache.pin_cap() {
                    let slot = ask(&mut cache, &style, &shaped, &format!("pin{at}"));
                    assert!(cache.pin(slot));
                }
            }
            let texts: Vec<Vec<String>> = (0..3_000)
                .map(|frame| (0..10).map(|at| format!("f{frame}-{at}")).collect())
                .collect();
            let mut worst = std::time::Duration::ZERO;
            let mut total = std::time::Duration::ZERO;
            for frame in &texts {
                cache.begin_frame();
                for text in frame {
                    let key = pin_key(&style, text);
                    let shape = Arc::clone(&shaped);
                    let started = std::time::Instant::now();
                    let _ = cache.insert(key, text, &style, shape);
                    let took = started.elapsed();
                    worst = worst.max(took);
                    total += took;
                }
            }
            println!(
                "pins {pins}: worst insert {worst:?}, mean {:?}, rescues {:?}",
                total / 30_000,
                cache.rescues
            );
        }
    }
}
