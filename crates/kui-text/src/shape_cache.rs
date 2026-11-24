//! The engine's shaped-text cache ([`ShapeCache`]): its entries in one
//! `Vec`, its own hash table over them ([`ShapeTable`]), and a frame clock
//! that picks the entry a full cache drops: the next one, from a hand, no
//! lookup has used this frame.

use std::num::NonZeroU16;
use std::sync::Arc;

use crate::style::TextStyle;
use crate::text_key::WidthKey;
use crate::{ShapedText, TextKey};

/// Where a [`ShapeCache`] holds a shape: its entry's index. An entry keeps
/// its slot until the cache drops it to make room, so a lookup's slot is
/// read right away, before the cache next changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot(u32);

struct CacheEntry {
    key: TextKey,
    /// The shaped string: the key holds only its hash, so every hit
    /// compares it.
    content: Box<str>,
    shaped: Arc<ShapedText>,
}

/// A [`ShapeTable`] bucket: the low half of a held key's hash, its entry's
/// index, and for an `Unbounded` entry the narrowest whole width its shape
/// fits ([`ShapedText::min_fit_px`]), so a request at a width the shape
/// does not fit passes the entry by without reading it. Eight bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bucket {
    /// The low 32 bits of the key's hash ([`tag_of`]). The bucket's home
    /// is the tag's low bits, so moving a bucket reads no entry, and a
    /// probe reads only the entries whose tag is the one it looks for.
    tag: u32,
    /// The entry's index, [`Self::EMPTY_SLOT`] in an empty bucket: the
    /// capacity is a `u16`, so every index fits below it.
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
    /// No entry: at most 65,535 entries ([`ShapeCache::new`]) have the
    /// slots 0 to 65,534, so no entry's slot is this.
    const EMPTY_SLOT: u16 = u16::MAX;
    /// An empty bucket.
    const EMPTY: Self = Self {
        tag: 0,
        slot: Self::EMPTY_SLOT,
        fit: Self::FIT_NONE,
    };

    /// The bucket for `shaped`, stored under `key` (in its shaping style:
    /// the fit reads only `max_lines` and `overflow`, which the scale
    /// leaves alone, so a request in the unscaled style reads the same).
    fn new(slot: u32, key: TextKey, shaped: &ShapedText, style: &TextStyle) -> Self {
        debug_assert!(slot < u32::from(Self::EMPTY_SLOT), "the capacity is a u16");
        let fit = if key.width() == WidthKey::Unbounded {
            Self::fit_of(shaped.min_fit_px(style))
        } else {
            Self::FIT_NONE
        };
        Self {
            tag: tag_of(&key),
            slot: slot as u16,
            fit,
        }
    }

    #[cfg(test)]
    const fn is_empty(self) -> bool {
        self.slot == Self::EMPTY_SLOT
    }

    /// The fit a bucket holds for a shape that fits from `min_fit_px`.
    fn fit_of(min_fit_px: Option<u32>) -> u16 {
        min_fit_px.map_or(Self::FIT_NONE, |px| px.min(u32::from(Self::FIT_ASK)) as u16)
    }

    /// Whether the shape may serve a request `px` wide: certainly, from a
    /// fit below [`Self::FIT_ASK`]; the shape decides from `FIT_ASK` on;
    /// [`Self::FIT_NONE`] serves none. One compare per bucket, since
    /// `px.min(FIT_ASK)` is the same for every bucket a probe reads.
    fn may_serve(self, px: u32) -> bool {
        u32::from(self.fit) <= px.min(u32::from(Self::FIT_ASK))
    }
}

const _: () = assert!(size_of::<Bucket>() == 8, "a bucket is two u32s");

/// The low half of `key`'s hash ([`TextKey::lane_hash`]): its bucket's
/// tag. The key's fields were hashed once, when it was made: this only
/// mixes in the width lane.
#[inline]
const fn tag_of(key: &TextKey) -> u32 {
    key.lane_hash() as u32
}

/// A full bucket's control byte ([`ShapeTable`]): the top seven bits of
/// its tag, with the high bit set, so it is never [`ShapeTable::EMPTY`].
/// A home takes the tag's low bits, at most 18 of them (262,144 buckets at
/// the 65,535 cap), so two tags in one run share these bits only by chance,
/// once in 128.
#[inline]
const fn control_of(tag: u32) -> u8 {
    0x80 | (tag >> 25) as u8
}

/// The cache's hash table: [`Bucket`]s in one array, a power of two long,
/// made at its full size and never grown, and a control byte per bucket in
/// a second array ([`control_of`] the bucket's tag, or [`Self::EMPTY`]). A
/// key's run starts at its home bucket, the tag's low bits, and goes on
/// bucket by bucket (linear probing, past the end to the front) to the
/// first empty one, which ends every probe.
///
/// A probe walks the control bytes and reads a bucket only where the
/// byte is its tag's. So a miss usually reads one byte of the control
/// array, 64 KB at the engine's capacity, and not the 512 KB bucket
/// array: in a full cache whose every request misses, the bucket array's
/// line is out of the nearest caches and cost each miss about 55 ns more
/// than F-354's hashbrown table, which ends a miss in its control bytes
/// the same way (F-353).
///
/// A removal moves the later buckets of the run back over the hole
/// (backward-shift deletion), each one that may sit there, so a run
/// never has a gap and the table holds no tombstone. So nothing fills
/// the table but its keys, and it never rehashes: an insert walks its
/// run to the first empty bucket and writes it, and a removal moves the
/// rest of one run. [`ShapeCache`] makes it with four buckets or more
/// per entry it holds, so a quarter of them at most are full and its runs
/// stay short.
struct ShapeTable {
    /// Per bucket, [`Self::EMPTY`] or [`control_of`] its tag.
    controls: Box<[u8]>,
    /// Kept in step with `controls`: an empty bucket is [`Bucket::EMPTY`].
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
            buckets: vec![Bucket::EMPTY; buckets].into_boxed_slice(),
        }
    }

    #[inline]
    fn mask(&self) -> usize {
        self.buckets.len() - 1
    }

    /// The first bucket in `tag`'s run with that tag that `is` accepts.
    #[inline]
    fn find(&self, tag: u32, is: impl FnMut(Bucket) -> bool) -> Option<Bucket> {
        self.position(tag, is).map(|at| self.buckets[at])
    }

    /// Where [`Self::find`]'s bucket is: the run's control bytes from
    /// `tag`'s home, reading the bucket only under a byte that is the
    /// tag's. The table always has an empty bucket ([`ShapeCache::new`]),
    /// so every probe ends.
    #[inline]
    fn position(&self, tag: u32, mut is: impl FnMut(Bucket) -> bool) -> Option<usize> {
        let mask = self.mask();
        let control = control_of(tag);
        let mut at = tag as usize & mask;
        loop {
            let byte = self.controls[at];
            if byte == Self::EMPTY {
                return None;
            }
            if byte == control {
                let bucket = self.buckets[at];
                if bucket.tag == tag && is(bucket) {
                    return Some(at);
                }
            }
            at = (at + 1) & mask;
        }
    }

    /// Put `bucket` at the end of its run. Its key is not held already.
    fn insert(&mut self, bucket: Bucket) {
        let mask = self.mask();
        let mut at = bucket.tag as usize & mask;
        while self.controls[at] != Self::EMPTY {
            at = (at + 1) & mask;
        }
        self.controls[at] = control_of(bucket.tag);
        self.buckets[at] = bucket;
    }

    /// Take out entry `slot`'s bucket, whose tag is `tag`, and close the
    /// hole: each later bucket of the run whose own run passes the hole
    /// (it sits past its home and the hole lies between the two) moves
    /// back into it, and the hole moves to where it was. The run ends at
    /// an empty bucket, which the hole becomes last.
    fn remove(&mut self, tag: u32, slot: u16) {
        let mask = self.mask();
        let mut hole = self.place_of(tag, slot);
        let mut at = hole;
        loop {
            at = (at + 1) & mask;
            let control = self.controls[at];
            if control == Self::EMPTY {
                break;
            }
            let bucket = self.buckets[at];
            let start = bucket.tag as usize & mask;
            // Its distance from its home, against the hole's distance back.
            if at.wrapping_sub(start) & mask >= at.wrapping_sub(hole) & mask {
                self.controls[hole] = control;
                self.buckets[hole] = bucket;
                hole = at;
            }
        }
        self.controls[hole] = Self::EMPTY;
        self.buckets[hole] = Bucket::EMPTY;
    }

    /// Where entry `slot`'s bucket, whose tag is `tag`, sits. Its run holds
    /// it, so when one control byte in the run is the tag's, that byte is
    /// its bucket's, and no bucket is read: a full cache's eviction then
    /// reads only the control bytes unless a later bucket of the run has to
    /// move back. Otherwise the buckets under the tag's byte are read for
    /// the slot.
    fn place_of(&self, tag: u32, slot: u16) -> usize {
        let mask = self.mask();
        let control = control_of(tag);
        let (mut at, mut first, mut matches) = (tag as usize & mask, 0, 0_u32);
        loop {
            let byte = self.controls[at];
            if byte == Self::EMPTY {
                break;
            }
            if byte == control {
                if matches == 0 {
                    first = at;
                }
                matches += 1;
            }
            at = (at + 1) & mask;
        }
        if matches == 1 {
            debug_assert_eq!(self.buckets[first].slot, slot, "the run's only byte");
            return first;
        }
        self.position(tag, |bucket| bucket.slot == slot)
            .expect("every entry is in the table")
    }

    /// The full buckets, after checking every run: from its home to where
    /// it sits, no bucket is empty, so a probe from its home finds it; and
    /// each control byte against its bucket.
    #[cfg(test)]
    fn check(&self) -> usize {
        let mask = self.mask();
        let mut full = 0;
        assert_eq!(self.controls.len(), self.buckets.len(), "a byte a bucket");
        for (at, (&control, bucket)) in self.controls.iter().zip(&*self.buckets).enumerate() {
            assert_eq!(
                control == Self::EMPTY,
                bucket.is_empty(),
                "bucket {at}'s control byte and bucket agree on empty"
            );
            if bucket.is_empty() {
                continue;
            }
            assert_eq!(
                control,
                control_of(bucket.tag),
                "bucket {at}'s control byte"
            );
            full += 1;
            let mut on = bucket.tag as usize & mask;
            while on != at {
                assert!(
                    !self.buckets[on].is_empty(),
                    "bucket {at} (home {}) is past a gap at {on}",
                    bucket.tag as usize & mask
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

/// Buckets per entry of capacity, at least ([`ShapeCache::new`]). Three
/// held the full cache's two-probe hits (a width the text wraps at) 12 %
/// slower than F-354's hashbrown table; four (512 KB of buckets and 64 KB
/// of control bytes at the engine's capacity) brought them level (F-353).
const TABLE_ROOM: usize = 4;

/// The engine's shaped-text cache, under [`TextKey`]s, with no lock and no
/// atomic, since only its engine reaches it.
///
/// The entries sit in one `Vec`, and the cache's own table maps each key
/// to its entry's index ([`ShapeTable`]). A lookup returns that index
/// ([`Slot`]), so a hit probes the table once per lane it reads: once
/// with no width, twice at most with one (the `Unbounded` lane, then the
/// key's own). The `Unbounded` probe passes by an entry whose shape does
/// not fit the request's width on the bucket's fit alone. A key is hashed
/// once, when it is made, and a bucket keeps the hash's low half
/// ([`TextKey::lane_hash`]), so a probe reads no field of the key, only
/// the buckets whose control byte holds the half's top seven bits, and
/// only the entries whose bucket holds the same half.
///
/// A full cache drops an entry the current frame has not used, by a clock
/// over frames: each entry keeps the frame it was last used in, a byte,
/// which a hit writes only when it is not the current frame's, so a
/// second hit in a frame writes nothing. To make room, a hand walks the
/// entries from where it last stopped and drops the first one not used
/// this frame; the new entry takes its slot as not used this frame
/// either, so a shape made once and never asked again goes first. The
/// engine's owner moves the frame on ([`Self::begin_frame`]), which
/// turns every entry back into one not used this frame without touching
/// any. The byte counts 255 frames, 0 to 254; the frame after 254 is 0
/// again and resets every entry's byte to 255, which no frame is, so a
/// byte stamped 255 frames or more ago never reads as this frame's: one
/// fill of the bytes (10 KB at the engine's capacity) every 255 frames.
///
/// So a frame never drops a shape it has used while one it has not used
/// is held: the cache keeps a frame's texts as least-recently-used order
/// does, and as F-354's list did (`the_cache_against_least_recently_used`).
/// A clock whose hand cleared the marks it passed (the cache's first
/// F-353 form) dropped texts the frame was still using once nearly every
/// entry was marked: 80 times the shapes a frame at 99.9 % of capacity.
///
/// When a frame has used every entry, its texts outnumber the cache: the
/// hand went round once in vain, so for the rest of that frame it drops
/// the entry under it without looking (the frame is crowded, counted in
/// [`Self::crowded_frames`]). The hand reads eight entries' frames a word.
/// An insert allocates nothing but the entry's text, and an entry keeps
/// its slot for as long as it is held.
///
/// The table is made at its full size and never rehashes (`ShapeTable`).
pub(crate) struct ShapeCache {
    table: ShapeTable,
    entries: Vec<CacheEntry>,
    /// Entries held at most: `entries` never grows past it.
    capacity: usize,
    /// Per slot, the frame its entry was last used in (a byte of
    /// [`Self::frame`]) or [`Self::OLD`]; a new entry's is the frame
    /// before. Whole words of eight, so the hand reads a word at a time; a
    /// slot past the capacity is never read.
    used: Box<[u8]>,
    /// The current frame, 0 to [`Self::LAST_FRAME`] ([`Self::begin_frame`]).
    frame: u8,
    /// Whether the hand went round once this frame and found every entry
    /// used: it then drops the entry under it until the frame ends.
    crowded: bool,
    /// The next slot the hand looks at.
    hand: u32,
    /// Shapes the cache dropped to make room ([`crate::TextEngine::evictions`]).
    evictions: u64,
    /// Frames whose texts outnumbered the cache ([`Self::crowded_frames`]).
    crowded_frames: u64,
}

impl ShapeCache {
    /// The last frame before the frame byte starts again at 0.
    const LAST_FRAME: u8 = 254;
    /// An entry's frame byte when it was last used before the current run
    /// of frames, or never: no frame is 255, so this frame has not used it.
    const OLD: u8 = u8::MAX;

    /// A cache of at most `capacity` entries, with its table of four
    /// buckets or more per entry, a power of two: 65,536 buckets (512 KB,
    /// and 64 KB of control bytes) for 10,000 entries.
    ///
    /// The capacity is a `u16`, so at most 65,535 entries: their slots
    /// run 0 to 65,534, all below an empty bucket's ([`Bucket::EMPTY_SLOT`]),
    /// and a cache at that capacity fills and drops entries as any other,
    /// with a table of 262,144 buckets (2 MB, and 256 KB of control
    /// bytes). More would need a wider bucket.
    pub(crate) fn new(capacity: NonZeroU16) -> Self {
        let capacity = usize::from(capacity.get());
        Self {
            table: ShapeTable::new((capacity * TABLE_ROOM).next_power_of_two()),
            entries: Vec::new(),
            capacity,
            used: vec![Self::OLD; capacity.div_ceil(8) * 8].into_boxed_slice(),
            frame: 0,
            crowded: false,
            hand: 0,
            evictions: 0,
            crowded_frames: 0,
        }
    }

    /// Shapes the cache dropped to make room.
    pub(crate) const fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Frames that used every entry and still asked for another shape:
    /// their texts outnumbered the cache, which then dropped shapes the
    /// frame was using.
    pub(crate) const fn crowded_frames(&self) -> u64 {
        self.crowded_frames
    }

    /// Start the next frame: every entry is one the frame has not used
    /// yet. Writes two fields and reads no entry, but after frame 254,
    /// every 255th frame, fills every entry's frame byte with [`Self::OLD`].
    pub(crate) fn begin_frame(&mut self) {
        self.crowded = false;
        if self.frame == Self::LAST_FRAME {
            self.frame = 0;
            self.used.fill(Self::OLD);
        } else {
            self.frame += 1;
        }
    }

    /// The entry under `key`, by key alone. Kept out of line: inlined
    /// into [`crate::TextEngine::shape_style`] beside the `Unbounded`
    /// probe, the hash table's probe grew the hit path's frame and a hit
    /// with no width measured 1.3 ns slower (F-354).
    #[inline(never)]
    pub(crate) fn slot_of(&self, key: TextKey) -> Option<u32> {
        let entries = &self.entries;
        self.table
            .find(tag_of(&key), |bucket| {
                entries[usize::from(bucket.slot)].key == key
            })
            .map(|bucket| u32::from(bucket.slot))
    }

    /// Where the shape for `key` is held, if it is: first the `Unbounded`
    /// entry, when it is exactly the shape `key`'s width would produce
    /// ([`ShapedText::fits`]), then `key` itself.
    ///
    /// The fit is checked in the table, on the bucket's width, before the
    /// entry is read: a request whose width the unbounded shape does not
    /// fit reads the entry's lane in the next probe. Only a shape too wide
    /// for the bucket to hold its fit is asked at each request.
    ///
    /// The own key's home bucket is not loaded ahead of the `Unbounded`
    /// probe. Before the control bytes, loading it early (through
    /// `black_box`, so it was not sunk) brought the full cache's wraps hit
    /// from 27.1 to 26.0 ns and its label cut from 27.9 to 26.4 ns, but a
    /// request the `Unbounded` entry serves paid the unused load, fits 21.0
    /// to 22.1 ns (F-353, 8 rotated rounds). With the control bytes, the
    /// table without it held wraps at 25.3 and label cut at 25.1 ns against
    /// F-354's 26.4 and 26.6, the same as with it (25.4 and 25.1; 10
    /// rotated rounds under load).
    pub(crate) fn find(&self, key: TextKey, content: &str, style: &TextStyle) -> Option<Slot> {
        let WidthKey::Px(px) = key.width() else {
            let slot = self.slot_of(key)?;
            return (&*self.entries[slot as usize].content == content).then_some(Slot(slot));
        };
        let unbounded = key.with_width(WidthKey::Unbounded);
        let entries = &self.entries;
        if let Some(bucket) = self.table.find(tag_of(&unbounded), |bucket| {
            bucket.may_serve(px) && entries[usize::from(bucket.slot)].key == unbounded
        }) {
            let entry = &entries[usize::from(bucket.slot)];
            if (bucket.fit != Bucket::FIT_ASK || entry.shaped.fits(style, Some(px as f32)))
                && &*entry.content == content
            {
                return Some(Slot(u32::from(bucket.slot)));
            }
        }
        let slot = self.slot_of(key)?;
        (&*self.entries[slot as usize].content == content).then_some(Slot(slot))
    }

    /// The shape in `slot`, its entry marked used this frame.
    pub(crate) fn get(&mut self, slot: Slot) -> &Arc<ShapedText> {
        self.visit(slot.0);
        self.shaped(slot)
    }

    /// The shape in `slot`, its entry's frame left as it is: an insert's
    /// entry starts as not used this frame.
    pub(crate) fn shaped(&self, slot: Slot) -> &Arc<ShapedText> {
        &self.entries[slot.0 as usize].shaped
    }

    /// Mark `slot` used this frame, writing only when it was not.
    #[inline]
    fn visit(&mut self, slot: u32) {
        let used = &mut self.used[slot as usize];
        if *used != self.frame {
            *used = self.frame;
        }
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
        let content = Box::from(content);
        // A held key (another text whose key hashed the same, or a shape
        // asked for again that no width serves) is replaced in place, its
        // fit with it, and marked used: nothing left to make room, so
        // nothing is counted.
        let entries = &self.entries;
        if let Some(at) = self.table.position(tag_of(&target), |bucket| {
            entries[usize::from(bucket.slot)].key == target
        }) {
            let slot = u32::from(self.table.buckets[at].slot);
            self.table.buckets[at] = Bucket::new(slot, target, &shaped, style);
            let entry = &mut self.entries[slot as usize];
            entry.content = content;
            entry.shaped = shaped;
            self.visit(slot);
            return Slot(slot);
        }
        let slot = if self.entries.len() < self.capacity {
            if self.entries.len() == self.entries.capacity() {
                // Doubling, but never past the capacity.
                let room = self.capacity - self.entries.len();
                self.entries
                    .reserve_exact(self.entries.len().max(16).min(room));
            }
            let slot = self.entries.len() as u32;
            self.entries.push(CacheEntry {
                key: target,
                content,
                shaped,
            });
            slot
        } else {
            let slot = self.victim();
            let entry = &mut self.entries[slot as usize];
            self.table.remove(tag_of(&entry.key), slot as u16);
            entry.key = target;
            entry.content = content;
            entry.shaped = shaped;
            self.evictions += 1;
            slot
        };
        self.used[slot as usize] = self.frame.wrapping_sub(1);
        let bucket = Bucket::new(slot, target, &self.entries[slot as usize].shaped, style);
        self.table.insert(bucket);
        Slot(slot)
    }

    /// The slot a full cache drops: the first from the hand whose entry
    /// this frame has not used, round past the last slot to the first. In
    /// a crowded frame, where a turn found every entry used, the hand's own
    /// slot. The hand moves on past the slot.
    fn victim(&mut self) -> u32 {
        let slot = if self.crowded {
            self.hand
        } else if let Some(slot) = self.unused_from(self.hand) {
            slot
        } else {
            self.crowded = true;
            self.crowded_frames += 1;
            self.hand
        };
        self.hand = if slot as usize + 1 == self.capacity {
            0
        } else {
            slot + 1
        };
        slot
    }

    /// The first slot from `from` on whose entry this frame has not used,
    /// round to the slots before it; `None` when it has used every one.
    /// Eight slots a word: in `from`'s word the slots from it on, then each
    /// next word whole (the last only up to the capacity), round to
    /// `from`'s word whole.
    fn unused_from(&self, from: u32) -> Option<u32> {
        const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
        const HIGH: u64 = 0x8080_8080_8080_8080;
        let now = u64::from(self.frame) * 0x0101_0101_0101_0101;
        let words = self.used.len() / 8;
        let held = if self.capacity.is_multiple_of(8) {
            u64::MAX
        } else {
            !(u64::MAX << (self.capacity % 8 * 8))
        };
        let first = from as usize / 8;
        for turn in 0..=words {
            let word = (first + turn) % words;
            let at = word * 8;
            let bytes: [u8; 8] = self.used[at..at + 8].try_into().expect("a word");
            let other = u64::from_le_bytes(bytes) ^ now;
            // A byte's high bit, where its frame is another than this one.
            let mut unused = (((other & LOW) + LOW) | other) & HIGH;
            if turn == 0 {
                unused &= u64::MAX << (from % 8 * 8);
            }
            if word == words - 1 {
                unused &= held;
            }
            if unused != 0 {
                return Some((at + unused.trailing_zeros() as usize / 8) as u32);
            }
        }
        None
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

    /// Whether this frame has used `slot`'s entry.
    #[cfg(test)]
    fn visited(&self, slot: u32) -> bool {
        self.used[slot as usize] == self.frame
    }

    /// The keys held, in slot order, after checking the table against
    /// itself and the entries, and the marks against the slots.
    #[cfg(test)]
    fn keys(&self) -> Vec<TextKey> {
        assert_eq!(
            self.table.check(),
            self.entries.len(),
            "one bucket an entry"
        );
        let keys: Vec<TextKey> = self.entries.iter().map(|entry| entry.key).collect();
        for (slot, key) in keys.iter().enumerate() {
            assert_eq!(self.slot_of(*key), Some(slot as u32), "the table finds it");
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
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SHAPE_CACHE_CAPACITY;
    use crate::engine::tests::fresh;
    use crate::library::tests::tuffy;

    fn bucket(tag: u32, slot: u16) -> Bucket {
        Bucket {
            tag,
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
                    .buckets
                    .iter()
                    .position(|bucket| !bucket.is_empty() && bucket.slot == slot)
            })
            .collect()
    }

    /// The slot `table` finds for `(tag, slot)`.
    fn found(table: &ShapeTable, (tag, slot): (u32, u16)) -> Option<u16> {
        table
            .find(tag, |bucket| bucket.slot == slot)
            .map(|bucket| bucket.slot)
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
        for (tag, slot) in held {
            table.insert(bucket(tag, slot));
        }
        assert_eq!(
            places(&table, &[0, 1, 2, 3]),
            [Some(6), Some(7), Some(0), Some(1)],
            "anchor: the run wraps past the end"
        );
        assert_eq!(table.check(), 4);
        for held in held {
            assert_eq!(found(&table, held), Some(held.1));
        }
        // From the run's start: each later bucket moves back one.
        table.remove(held[0].0, 0);
        assert_eq!(
            places(&table, &[0, 1, 2, 3]),
            [None, Some(6), Some(7), Some(0)]
        );
        // From its middle: slot 3 (home 6) moves back past the end.
        table.remove(held[2].0, 2);
        assert_eq!(places(&table, &[1, 2, 3]), [Some(6), None, Some(7)]);
        assert_eq!(table.check(), 2);
        for held in [held[1], held[3]] {
            assert_eq!(found(&table, held), Some(held.1));
        }
        for held in [held[0], held[2]] {
            assert_eq!(found(&table, held), None);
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
        for (tag, slot) in held {
            table.insert(bucket(tag, slot));
        }
        assert_eq!(
            places(&table, &[0, 4, 1, 2]),
            [Some(6), Some(0), Some(7), Some(1)],
            "anchor"
        );
        table.remove(held[2].0, 1);
        assert_eq!(
            places(&table, &[0, 4, 1, 2]),
            [Some(6), Some(0), None, Some(7)]
        );
        assert_eq!(table.check(), 3);
        for held in [held[0], held[1], held[3]] {
            assert_eq!(found(&table, held), Some(held.1));
        }
    }

    /// Tags in one run: two whose control bytes differ, two that share a
    /// control byte and differ below it, and one whose top bits are clear.
    /// Each is found, a tag that is held by none is not (whether its byte
    /// is a held one's or not), and a removal moves the control bytes with
    /// their buckets: of a bucket whose byte is its run's only one, and of
    /// one whose byte another bucket of the run shares.
    #[test]
    fn a_run_tells_tags_apart_by_control_byte_and_tag() {
        // Home 2 of 8, with `top` as the tag's top seven bits.
        let tag = |top: u32, middle: u32| (top << 25) | (middle << 3) | 2;
        let held = [
            (tag(1, 0), 0),
            (tag(2, 0), 1),
            (tag(1, 1), 2),
            (tag(0, 0), 3),
        ];
        let mut table = ShapeTable::new(8);
        for (tag, slot) in held {
            table.insert(bucket(tag, slot));
        }
        assert_eq!(
            places(&table, &[0, 1, 2, 3]),
            [Some(2), Some(3), Some(4), Some(5)],
            "anchor: one run"
        );
        assert_eq!(
            [2, 3, 4, 5].map(|at| table.controls[at]),
            [0x81, 0x82, 0x81, 0x80],
            "anchor: the first and third share a byte"
        );
        assert_eq!(table.check(), 4);
        for held in held {
            assert_eq!(found(&table, held), Some(held.1));
            assert_eq!(
                table.find(held.0, |_| true).map(|bucket| bucket.slot),
                Some(held.1),
                "its tag alone finds it"
            );
        }
        for stranger in [tag(3, 0), tag(1, 2), tag(2, 1)] {
            assert_eq!(table.find(stranger, |_| true), None, "{stranger:#x}");
        }
        table.remove(held[1].0, 1);
        assert_eq!(places(&table, &[0, 2, 3]), [Some(2), Some(3), Some(4)]);
        assert_eq!(table.check(), 3);
        for held in [held[0], held[2], held[3]] {
            assert_eq!(found(&table, held), Some(held.1));
        }
        assert_eq!(found(&table, held[1]), None);
        // The third shares its run's byte with the first: the slot tells
        // them apart. The last is its run's only 0x80.
        table.remove(held[2].0, 2);
        assert_eq!(places(&table, &[0, 2, 3]), [Some(2), None, Some(3)]);
        table.remove(held[3].0, 3);
        assert_eq!(places(&table, &[0, 2, 3]), [Some(2), None, None]);
        assert_eq!(table.check(), 1);
        assert_eq!(found(&table, held[0]), Some(0));
    }

    /// The table against a plain list over a long random mix of inserts and
    /// removals, its tags crowded into the last four homes of 16 buckets
    /// and three tags a home, so runs are long, wrap past the end and hold
    /// equal tags, and a removal moves buckets across the end. At most five
    /// held, the cache's load: every held bucket found, no other, and no
    /// run with a gap, after each change.
    #[test]
    fn the_table_holds_what_a_list_holds() {
        const SLOTS: u16 = 5;
        let mut table = ShapeTable::new(16);
        let mut held: Vec<(u32, u16)> = Vec::new();
        let (mut inserts, mut removals, mut wrapped) = (0, 0, 0);
        let mut seed = 0x9e37_79b9_u32;
        for _ in 0..20_000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let pick = seed >> 8;
            if held.len() < usize::from(SLOTS) && (held.is_empty() || pick & 1 == 0) {
                let slot = (0..SLOTS)
                    .find(|slot| held.iter().all(|&(_, held)| held != *slot))
                    .expect("a free slot");
                let tag = (((pick >> 1) % 3) << 4) | (12 + (pick >> 3) % 4);
                table.insert(bucket(tag, slot));
                held.push((tag, slot));
                inserts += 1;
            } else {
                let (tag, slot) = held.swap_remove((pick >> 1) as usize % held.len());
                table.remove(tag, slot);
                removals += 1;
            }
            assert_eq!(table.check(), held.len());
            for &held in &held {
                assert_eq!(found(&table, held), Some(held.1));
            }
            wrapped += usize::from(table.buckets[..4].iter().any(|bucket| !bucket.is_empty()));
        }
        assert!(
            inserts > 5_000 && removals > 5_000 && wrapped > 1_000,
            "anchor: {inserts} inserts, {removals} removals, {wrapped} wrapped"
        );
    }

    /// The cache against a plain model of its clock over frames, over long
    /// mixes of hits and misses: a slot per entry, a frame per slot, the
    /// frame now, and a hand that drops the first slot this frame has not
    /// used, or, in a crowded frame, the slot under it. The same keys in
    /// the same slots, the same frames, the same hand, the same evictions
    /// and the same crowded frames after every lookup. Room for one entry,
    /// then sizes about a word of eight frames, and 130, whose last word is
    /// part full. Three frames of a few lookups at random, then one that
    /// uses every entry and asks for four texts more, so the hand finds
    /// unused entries across words and past the end, and frames crowd; past
    /// 255 frames, so the frame byte starts again at 0 and every slot's
    /// frame resets.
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
            let mut slots: Vec<&str> = Vec::new();
            let mut used: Vec<u8> = Vec::new();
            let (mut frame, mut crowded, mut hand) = (0_u8, false, 0);
            let (mut evictions, mut crowded_frames) = (0_u64, 0_u64);
            let (mut hits, mut crossed, mut resets) = (0_usize, 0_usize, 0_usize);
            let (mut frames, mut asked) = (0_usize, 0_usize);
            // About 320 frames: past 255, so the frame byte starts again.
            let lookups = (room * 3 + 16) * 80;
            let mut seed = 0x2545_f491_u32;
            for _ in 0..lookups {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let pick = (seed >> 16) as usize;
                // Three frames of about 4 lookups at random, then one that
                // asks the first `room` texts three times round, so it uses
                // every entry, then 4 others: it crowds.
                let long = frames % 4 == 3;
                if (long && asked == 3 * room + 4) || (!long && pick.is_multiple_of(4)) {
                    cache.begin_frame();
                    if frame == 254 {
                        frame = 0;
                        used.fill(u8::MAX);
                        resets += 1;
                    } else {
                        frame += 1;
                    }
                    crowded = false;
                    frames += 1;
                    asked = 0;
                }
                let text = if frames % 4 == 3 && asked < 3 * room {
                    texts[asked % room].as_str()
                } else if frames % 4 == 3 {
                    texts[room + (pick >> 2) % (2 * room)].as_str()
                } else if pick & 2 == 0 {
                    texts[(pick >> 2) % room.div_ceil(2)].as_str()
                } else {
                    texts[(pick >> 2) % texts.len()].as_str()
                };
                asked += 1;
                if let Some(slot) = cache.find(key(text), text, &style) {
                    let _ = cache.get(slot);
                    hits += 1;
                } else {
                    cache.insert(key(text), text, &style, Arc::clone(&shaped));
                }
                if let Some(at) = slots.iter().position(|held| *held == text) {
                    used[at] = frame;
                } else if slots.len() < room {
                    slots.push(text);
                    used.push(frame.wrapping_sub(1));
                } else {
                    let unused = (0..room)
                        .map(|step| (hand + step) % room)
                        .find(|&slot| used[slot] != frame);
                    let slot = match unused {
                        Some(slot) if !crowded => slot,
                        _ => {
                            if !crowded {
                                crowded = true;
                                crowded_frames += 1;
                            }
                            hand
                        }
                    };
                    crossed += usize::from(slot / 8 != hand / 8 || slot < hand);
                    slots[slot] = text;
                    used[slot] = frame.wrapping_sub(1);
                    hand = (slot + 1) % room;
                    evictions += 1;
                }
                let expected: Vec<TextKey> = slots.iter().map(|text| key(text)).collect();
                assert_eq!(cache.keys(), expected, "room {room}");
                assert_eq!(&cache.used[..slots.len()], used, "room {room}");
                assert_eq!(
                    (
                        cache.hand as usize,
                        cache.evictions,
                        cache.crowded,
                        cache.crowded_frames
                    ),
                    (hand, evictions, crowded, crowded_frames),
                    "room {room}"
                );
            }
            println!(
                "room {room}: {hits} hits, {evictions} evictions, {crossed} crossed, \
                 {crowded_frames} crowded, {frames} frames, {resets} resets"
            );
            assert!(
                hits * 10 > lookups
                    && evictions as usize * 10 > lookups
                    && (crossed > 10 || room == 1)
                    && crowded_frames > 10
                    && resets > 0,
                "anchor: room {room}: both paths ran often, the hand found unused entries \
                 across a word or the end (room 1 has one slot), frames crowded, and the frame \
                 byte started again ({hits} \
                 hits, {evictions} evictions, {crossed} crossed, {crowded_frames} crowded, \
                 {frames} frames, {resets} resets)"
            );
        }
    }

    /// The capacity's limit, 65,535 entries: slots 0 to 65,534, every one
    /// below an empty bucket's, in 262,144 buckets. Such a cache fills,
    /// finds every key at its slot, and drops entries as any other: slot 0
    /// first; with every entry used this frame, the hand goes once round
    /// (the last word holds seven slots) and drops the slot under it, and
    /// the rest of the crowded frame drops in the hand's order, past the
    /// last slot to the first; and the next frame drops an entry it has not
    /// used, from the hand on.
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
        assert_eq!(u32::from(Bucket::EMPTY_SLOT), 65_535, "past the last slot");

        let (one, text) = key(65_535);
        let slot = cache.insert(one, &text, &style, Arc::clone(&shaped));
        assert_eq!((slot, cache.evictions, cache.hand), (Slot(0), 1, 1));
        assert_eq!(cache.slot_of(held[0]), None, "slot 0's key is out");

        for slot in 0..65_535 {
            let _ = cache.get(Slot(slot));
        }
        let (two, text) = key(65_536);
        let slot = cache.insert(two, &text, &style, Arc::clone(&shaped));
        assert_eq!(
            (slot, cache.evictions, cache.hand, cache.crowded_frames),
            (Slot(1), 2, 2, 1),
            "every entry used: the hand's slot, and the frame is crowded"
        );
        cache.hand = 65_534;
        let (three, text) = key(65_537);
        let slot = cache.insert(three, &text, &style, Arc::clone(&shaped));
        assert_eq!(
            (slot, cache.hand, cache.crowded_frames),
            (Slot(65_534), 0, 1),
            "the hand wraps, with no second turn"
        );
        let keys = cache.keys();
        assert_eq!((keys[0], keys[1], keys[65_534]), (one, two, three));
        assert_eq!(keys[2..65_534], held[2..65_534]);

        // The next frame has used none: the hand's slot, 0, goes.
        cache.begin_frame();
        let _ = cache.get(Slot(0));
        let (four, text) = key(65_538);
        let slot = cache.insert(four, &text, &style, Arc::clone(&shaped));
        assert_eq!((slot, cache.hand), (Slot(1), 2), "slot 0, used, stays");
        assert_eq!(cache.keys()[0], one);
    }

    /// A frame byte stamped any number of frames ago never reads as this
    /// frame's: the byte counts 255 frames and then resets every slot's.
    /// So a frame that used every entry, 255 or 510 frames back, leaves no
    /// entry looking used, and a miss then drops one without crowding the
    /// frame.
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
                "{frames} frames on, no entry is used"
            );
        }
        let key = TextKey::scaled_px("new", &style, None, 1.0);
        cache.insert(key, "new", &style, Arc::clone(&shaped));
        assert_eq!(
            (cache.evictions, cache.crowded_frames),
            (1, 0),
            "a miss drops an unused entry"
        );
    }

    /// A hit compares the text, not only its key: the same key with other
    /// text stands for a hash collision, which no two real texts can be
    /// made to stage. The key's own slot and the `Unbounded` slot a
    /// fitting bounded request is served from both compare it. A shape
    /// stored under a held key replaces that entry in place, even in a full
    /// cache: no second entry, no eviction counted, and the entry is marked
    /// used.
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
        assert!(!cache.visited(slot.0), "anchor: alpha is not marked used");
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
        assert!(cache.visited(slot.0), "and marked used");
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
        let bucket = |fit| Bucket {
            tag: 0,
            slot: 0,
            fit,
        };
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

    /// A shape stored under a held key takes over the bucket's fit too: a
    /// wider shape is not served at the narrower shape's width.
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
        // Other text under alpha's key stands for a hash collision.
        let text = "alpha beta gamma delta";
        let wide = fresh(&library, text, &style, 1.0, None);
        let wide_fit = wide.min_fit_px(&style).expect("it fits");
        assert!(
            wide_fit > narrow_fit + 10,
            "anchor: {wide_fit} vs {narrow_fit} px"
        );
        assert_eq!(cache.insert(unbounded, text, &style, Arc::new(wide)), slot);
        assert_eq!(
            cache.find(at(narrow_fit + 5), text, &style),
            None,
            "the wider shape does not fit at the narrower one's width"
        );
        assert_eq!(cache.find(at(wide_fit), text, &style), Some(slot));
    }

    /// Two texts whose keys in `width`'s lane share the low 32 bits of
    /// their hashes, a bucket's whole tag, found by searching about 80,000
    /// texts.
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
    /// the `Unbounded` one, and an insert's look for a held key). With no
    /// width, each is found at its own slot, the second one past the first
    /// in the same run, and a width the shape fits is served from the
    /// second's `Unbounded` entry, not the first's; with the first dropped,
    /// the second is still found and the first is not. Two bounded keys
    /// that share a tag in their own lane are each found at their own slot.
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

        // The first is dropped to make room; the second stays found.
        let third = key("third", None);
        cache.insert(third, "third", &style, Arc::clone(&shaped));
        assert_eq!(cache.find(key(&first, None), &first, &style), None);
        assert_eq!(cache.find(key(&second, None), &second, &style), Some(two));
        assert_eq!(cache.keys(), [third, key(&second, None)]);

        // Bounded keys, through the own key's probe.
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
    /// displaced (the early load of its home and the probe that goes on
    /// from it), a wide one is served from the unbounded entry, and a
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
        // 256 entries, the capacity: a table of 1,024 buckets.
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

    /// Shapes per frame, once warm, of the cache and of least-recently-used
    /// order (F-354's) on the same lookups, at `capacity`: each frame asks
    /// for `hot` texts, then for the new texts of this frame and of the
    /// frames before that are still alive, `new` a frame living `lives`
    /// frames; `warm` frames to warm, `counted` counted. The order is a
    /// model beside the cache: a stamp per held text, the oldest dropped.
    fn against_least_recently_used(
        capacity: NonZeroU16,
        (hot, new, lives): (usize, usize, usize),
        warm: usize,
        counted: usize,
    ) -> (usize, usize) {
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
            let young = born.flat_map(|birth| (0..new).map(move |index| (birth, index)));
            let young: Vec<(TextKey, String)> = young
                .map(|(birth, index)| format!("n{birth}.{index}"))
                .map(|text| (key(&text), text))
                .collect();
            for (asked, text) in hot.iter().chain(&young) {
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
            }
        }
        (made, least)
    }

    /// Gate (e) of F-353: at the engine's capacity, on every row the cache
    /// makes no more shapes a frame than least-recently-used order, which
    /// F-354's cache followed exactly on these rows (a probe through the
    /// engine). The rows: far under the capacity; live texts at 93, 98,
    /// 99 and 99.9 % of it, turning over; at it; and past it, where both
    /// remake every text. 100 frames to warm, 200 counted. Long, so
    /// ignored: run it in release with `--ignored --nocapture`.
    #[test]
    #[ignore = "long: run in release with --ignored --nocapture"]
    fn the_cache_against_least_recently_used() {
        for row in [
            (990, 10, 1),
            (9_000, 100, 3),
            (9_500, 100, 3),
            (9_500, 50, 8),
            (9_890, 10, 10),
            (9_900, 100, 1),
            (9_990, 10, 1),
            (10_500, 10, 1),
        ] {
            let (made, least) = against_least_recently_used(SHAPE_CACHE_CAPACITY, row, 100, 200);
            let (hot, new, lives) = row;
            println!(
                "{hot} hot, {new} new a frame living {lives}: cache {:.1}, least recently used \
                 {:.1} shapes a frame (floor {new})",
                made as f64 / 200.0,
                least as f64 / 200.0,
            );
            assert!(made <= least, "{row:?}: {made} shapes against {least}");
        }
    }

    /// The same rows scaled to a cache of 100 entries: no more shapes than
    /// least-recently-used order on any, and the floor, the new texts
    /// alone, wherever the live texts fit; past the capacity, that order
    /// remakes every text.
    #[test]
    fn a_frame_keeps_the_texts_it_uses() {
        let capacity = NonZeroU16::new(100).expect("nonzero");
        for (row, floor) in [
            ((9, 1, 1), true),
            ((90, 1, 3), true),
            ((95, 1, 3), true),
            ((95, 1, 5), true),
            ((89, 1, 10), true),
            ((99, 1, 1), true),
            ((105, 1, 1), false),
        ] {
            let (made, least) = against_least_recently_used(capacity, row, 30, 60);
            assert!(made <= least, "{row:?}: {made} shapes against {least}");
            let (hot, new, _) = row;
            if floor {
                assert_eq!((made, least), (new * 60, new * 60), "{row:?}");
            } else {
                assert_eq!(
                    least,
                    (hot + new) * 60,
                    "anchor: {row:?} remakes every text"
                );
            }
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

    /// The cache at the engine's capacity under steady misses, each one
    /// dropping an entry: what an insert costs, one by one and in batches
    /// of 1,024, and the inserts over 20 µs with the miss each fell at, in
    /// two runs of the same keys. The cache's table is made at its size and
    /// never rehashes, so no miss is slow in both runs ([`slow_in_both`]):
    /// a miss slow in one run only was the machine's. Its control
    /// ([`the_control_rehashes`]) is the table the cache had before, whose
    /// rehashes are slow in both. Timing, so ignored: run it in release
    /// with `--ignored --nocapture`, on a quiet machine. On a loaded one,
    /// two runs with `n1` and `n2` slow misses share one by chance about
    /// `n1 * n2 / 6,000,000` times (a few runs in a hundred at a few hundred
    /// slow misses a run): run it again before reading a shared miss as the
    /// table's.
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

        // A clock read per insert costs about a timer tick (42 ns) on its
        // own, as much as the insert: time inserts in batches, the keys
        // made before each batch, for what an insert costs.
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

    /// What a miss's insert costs in a crowded frame: every entry used this
    /// frame, so the hand goes a whole turn before it drops the slot under
    /// it, the cache's worst insert, at the engine's capacity (1,250 words
    /// of frames) and at the limit (8,192); and the next insert of that
    /// frame, which drops the hand's slot with no turn. The fastest, median
    /// and slowest of 101 of each, each frame after a hit on every entry.
    /// Timing, so ignored: run it in release with `--ignored --nocapture`.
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
                    "anchor: the hand went a whole turn and found every entry used"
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

    /// The control for [`a_full_cache_never_rehashes`]: the table the
    /// cache had before (F-354's), a hashbrown table made here with room
    /// for the capacity, given the same keys and dropping the oldest, as
    /// that cache did under misses alone, in two runs of the same keys. It
    /// rehashes about every 218,000 misses, each rehash an insert over
    /// 20 µs at the same miss in every run: the timing must see one, and
    /// [`slow_in_both`], the cache's check, must find a rehash among the
    /// misses slow in both runs. Timing, so ignored: run it in release with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn the_control_rehashes() {
        use std::time::Instant;

        use hashbrown::HashTable;

        /// The oldest key out, `key` in its slot.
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
            // Filled as the cache is, its last fill insert the first to drop
            // a key.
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
                // The table's room (its keys plus the inserts it has room
                // for) moves by one at most across an insert that does not
                // rehash; a rehash gives it thousands back.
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
}
