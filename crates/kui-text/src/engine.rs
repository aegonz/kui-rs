//! The owned text engine: shaping with no lock.
//!
//! A [`TextEngine`] owns its font system, its style table and its shape
//! cache. It is `Send` and not `Sync`, and every method that changes it
//! takes `&mut self`, so it is never shared and needs no lock: a cache hit
//! takes none, allocates nothing and touches no atomic. Engines are built
//! from one [`FontLibrary`], so face ids agree between them, and their
//! shapes name each glyph's face by its index in the library's face table
//! ([`crate::GlyphKey`]): a raster thread rasterizes the keys with the
//! library's [`crate::RasterFaces`], with no engine at all.
//!
//! A miss builds a `TextBuffer` (ellipsis search, separator guard, letter
//! spacing) and keeps the `ShapedText` made from it. Widths come in whole
//! device pixels ([`TextEngine::shape`]), keyed in one lane
//! ([`WidthKey::Px`]), and a fitting shape is shared across widths under
//! `Unbounded` ([`ShapedText::fits`]). There is no laid-out alias: a caller
//! paints at the width it measured at, so it asks for the same key twice.
//!
//! Before its first frame, an engine prewarms the styles the app declares
//! ([`TextEngine::prewarm`]): their scans, faces and shape plans are paid
//! then, so their first shape in a frame pays none.

use std::cell::Cell;
use std::marker::PhantomData;
use std::num::NonZeroU16;
use std::sync::Arc;

use cosmic_text::fallback::FontFallbackIter;
use cosmic_text::{Buffer, CacheKeyFlags, FontSystem as CosmicFontSystem};
use hashbrown::HashTable;

use crate::face_table::FaceTable;
use crate::family::FontFamily;
use crate::glyph_bounds::GlyphBounds;
use crate::glyph_key::NO_FACE;
use crate::library::{FamilyStatus, FontLibrary, family_status};
use crate::match_ledger::FontMatchLedger;
use crate::numeric::table::NumericTables;
use crate::numeric::{NumericFace, NumericKey};
use crate::prewarm::{FontSpec, PREWARM_SAMPLE, TemplateKey, template_glyphs_of};
use crate::raster::{FaceKey, RasterFont};
use crate::separators::guard_paragraph_separators;
use crate::style::{TextShaping, TextStyle};
use crate::text_buffer::{
    PLACEHOLDER_METRICS, caret_x_in_line, push_caret_stops, text_style_to_attrs,
};
use crate::text_key::WidthKey;
use crate::{PositionedGlyph, ShapedText, TextBuffer, TextKey};

/// Entries a shape cache holds, until the cache is bounded by bytes.
const SHAPE_CACHE_CAPACITY: NonZeroU16 = NonZeroU16::new(10_000).expect("a nonzero capacity");

/// Lines a scratch buffer may hold and still be kept for the next shape
/// ([`TextEngine::keep_scratch`]): a buffer with room for more is dropped,
/// so one large text does not keep its memory for the engine's life.
const SCRATCH_MAX_LINES: usize = 8;

/// Bytes of text a scratch buffer may hold and still be kept, the same
/// way: about 512 glyphs, whose shape and layout a kept buffer holds
/// (roughly 180 bytes a glyph).
const SCRATCH_MAX_TEXT: usize = 512;

/// A style registered with one engine ([`TextEngine::style`]): a dense
/// index into that engine's style table.
///
/// It is meaningless to any other engine, except that every engine
/// prepared from one declaration ([`TextEngine::prepared`]) gives each
/// declared style the id
/// [`DeclaredStyles::declare`](crate::DeclaredStyles::declare) returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StyleId(u16);

impl StyleId {
    /// The id at `index` in a style table.
    pub(crate) const fn at(index: u16) -> Self {
        Self(index)
    }

    /// The index into the engine's style table.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A registered style, whether its family is installed, and the key of
/// its numeric table when a prewarm declared it.
#[derive(Debug)]
struct ResolvedStyle {
    style: TextStyle,
    status: FamilyStatus,
    numeric: Option<NumericKey>,
    /// Its one-line box at the scale whose bits it holds
    /// ([`TextEngine::line_box`]).
    line_box: Option<(u32, LineBox)>,
}

/// One line of a style with no text in it, in device pixels at the scale
/// it was asked at ([`TextEngine::line_box`]): what a label that shows
/// nothing reports, so its row keeps its baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineBox {
    /// The line's height, rounded up: a one-line shape's
    /// [`ShapedText::size`] height.
    pub height: f32,
    /// The baseline from the line's top: the
    /// [`ShapedText::first_baseline`] of a one-line shape of the prewarm
    /// sample (`"Ag 0123456789.,-+%:()"`) in the style. A face that lacks one of
    /// its characters brings a fallback face into that line, whose ascent
    /// can move the baseline off the one the style's own text draws on.
    pub baseline: f32,
}

/// One family this engine has resolved.
#[derive(Debug)]
struct FamilyState {
    family: FontFamily,
    status: FamilyStatus,
    /// For a missing family, the face cosmic-text shaped it in, named
    /// once the first shape that drew a glyph reported it.
    fallback: Option<String>,
    /// Warnings logged: at most one per engine.
    reports: u32,
}

/// No entry: the end of the cache's recency list.
const NO_SLOT: u32 = u32::MAX;

/// Where a [`ShapeCache`] holds a shape: its entry's index. It stays good
/// until the cache next changes, so a lookup's slot is read right away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot(u32);

struct CacheEntry {
    key: TextKey,
    /// The shaped string: the key holds only its hash, so every hit
    /// compares it.
    content: Box<str>,
    shaped: Arc<ShapedText>,
    /// The entry used next after this one, [`NO_SLOT`] for the newest.
    newer: u32,
    /// The entry used last before this one, [`NO_SLOT`] for the oldest.
    older: u32,
}

/// A [`ShapeCache`] table bucket: an entry's index, and for an
/// `Unbounded` entry the narrowest whole width its shape fits
/// ([`ShapedText::min_fit_px`]), so a request at a width the shape does
/// not fit passes the entry by without reading it. Four bytes, as the
/// bare `u32` index was, so the table's memory is the same.
#[derive(Clone, Copy, Debug)]
struct Bucket {
    /// The entry's index: the capacity is a `u16`, so every index fits.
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
    fn may_serve(self, px: u32) -> bool {
        u32::from(self.fit) <= px.min(u32::from(Self::FIT_ASK))
    }
}

const _: () = assert!(size_of::<Bucket>() == 4, "a bucket is as small as a u32");

/// The engine's shaped-text cache, under [`TextKey`]s, least recently used
/// out first, with no lock and no atomic, since only its engine reaches it.
///
/// The entries sit in one `Vec`, linked newest to oldest by index, and a
/// hash table maps each key to its entry's index ([`Bucket`]). A lookup
/// returns that index ([`Slot`]) and marking the entry used follows it, so
/// a hit probes the table once per lane it reads: once with no width,
/// twice at most with one (the `Unbounded` lane, then the key's own). The
/// `Unbounded` probe passes by an entry whose shape does not fit the
/// request's width on the bucket's fit alone. A key is hashed
/// once, when it is made, and the table takes that word as the hash
/// ([`TextKey::lane_hash`]), so a probe hashes nothing. A full cache
/// overwrites its oldest entry in place, so an insert allocates nothing
/// but the entry's text.
///
/// The table is made with room for four keys per entry, about 330 KB at
/// 10,000 entries. An eviction in a crowded table leaves a tombstone, and
/// once tombstones use up the table's room an insert rehashes it, 70 to
/// 130 µs at 10,000 entries: a frame hitch on a miss. Under steady
/// misses (`a_full_cache_rehashes_rarely`), a table made with room for
/// the capacity grows once (164 KB) and then rehashes every 218,000
/// misses or so; with room for four times the capacity it rehashed once
/// in 6,000,000, at miss 3,479,260.
struct ShapeCache {
    /// Each held key's entry index and fit, hashed by the key.
    table: HashTable<Bucket>,
    entries: Vec<CacheEntry>,
    /// Entries held at most: `entries` never grows past it.
    capacity: usize,
    /// The most recently used entry, [`NO_SLOT`] while the cache is empty.
    newest: u32,
    /// The least recently used entry, the next one out.
    oldest: u32,
    /// Shapes the cache dropped, least recently used, to make room
    /// ([`TextEngine::evictions`]).
    evictions: u64,
}

/// The table's room, in keys per entry of capacity ([`ShapeCache`]).
const TABLE_ROOM: usize = 4;

impl ShapeCache {
    /// A `u16` capacity keeps every index in a [`Bucket`] and below
    /// [`NO_SLOT`].
    fn new(capacity: NonZeroU16) -> Self {
        Self::with_table(capacity, capacity.get() as usize * TABLE_ROOM)
    }

    /// A cache of `capacity` entries whose table starts with room for
    /// `table` keys. Tests start it small, so it grows and rehashes.
    fn with_table(capacity: NonZeroU16, table: usize) -> Self {
        let capacity = capacity.get() as usize;
        Self {
            table: HashTable::with_capacity(table),
            entries: Vec::new(),
            capacity,
            newest: NO_SLOT,
            oldest: NO_SLOT,
            evictions: 0,
        }
    }

    /// The entry under `key`, by key alone. Kept out of line: inlined
    /// into [`TextEngine::shape_style`] beside the `Unbounded` probe, it
    /// grew the hit path's frame and a hit with no width measured 1.3 ns
    /// slower (`hit_costs`' no-width row, 13.8 against 12.5 ns).
    #[inline(never)]
    fn slot_of(&self, key: TextKey) -> Option<u32> {
        let entries = &self.entries;
        self.table
            .find(key.lane_hash(), |bucket| {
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
    fn find(&self, key: TextKey, content: &str, style: &TextStyle) -> Option<Slot> {
        let WidthKey::Px(px) = key.width() else {
            let slot = self.slot_of(key)?;
            return (&*self.entries[slot as usize].content == content).then_some(Slot(slot));
        };
        let unbounded = key.with_width(WidthKey::Unbounded);
        let entries = &self.entries;
        if let Some(&bucket) = self.table.find(unbounded.lane_hash(), |bucket| {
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

    /// The shape in `slot`, marked most recently used.
    fn get(&mut self, slot: Slot) -> &Arc<ShapedText> {
        self.touch(slot.0);
        self.shaped(slot)
    }

    /// The shape in `slot`, left where it is in the recency list: an
    /// insert's slot is the newest already.
    fn shaped(&self, slot: Slot) -> &Arc<ShapedText> {
        &self.entries[slot.0 as usize].shaped
    }

    /// Store `shaped`, made for `key`'s request in `style` (the shaping
    /// style): under `Unbounded` when it is the unbounded shape, else under
    /// `key`. Returns the slot it went into.
    fn insert(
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
        // A held key (another text whose key hashed the same) is replaced
        // in place, its fit with it: nothing left to make room, so nothing
        // is counted.
        let entries = &self.entries;
        if let Some(bucket) = self.table.find_mut(target.lane_hash(), |bucket| {
            entries[usize::from(bucket.slot)].key == target
        }) {
            let slot = u32::from(bucket.slot);
            *bucket = Bucket::new(slot, target, &shaped, style);
            let entry = &mut self.entries[slot as usize];
            entry.content = content;
            entry.shaped = shaped;
            self.touch(slot);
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
                newer: NO_SLOT,
                older: NO_SLOT,
            });
            slot
        } else {
            let slot = self.oldest;
            let left = self.entries[slot as usize].key;
            self.table
                .find_entry(left.lane_hash(), |bucket| u32::from(bucket.slot) == slot)
                .expect("every entry is in the table")
                .remove();
            self.unlink(slot);
            let entry = &mut self.entries[slot as usize];
            entry.key = target;
            entry.content = content;
            entry.shaped = shaped;
            self.evictions += 1;
            slot
        };
        self.link_newest(slot);
        let bucket = Bucket::new(slot, target, &self.entries[slot as usize].shaped, style);
        let entries = &self.entries;
        self.table
            .insert_unique(target.lane_hash(), bucket, |bucket| {
                entries[usize::from(bucket.slot)].key.lane_hash()
            });
        Slot(slot)
    }

    /// Move `slot` to the newest end of the recency list. Unless it is the
    /// newest already, it has a newer entry and the list is not empty, so
    /// only its older side can be the list's end.
    fn touch(&mut self, slot: u32) {
        let newest = self.newest;
        if slot == newest {
            return;
        }
        let entry = &self.entries[slot as usize];
        let (newer, older) = (entry.newer, entry.older);
        self.entries[newer as usize].older = older;
        if older == NO_SLOT {
            self.oldest = newer;
        } else {
            self.entries[older as usize].newer = newer;
        }
        self.entries[newest as usize].newer = slot;
        let entry = &mut self.entries[slot as usize];
        entry.newer = NO_SLOT;
        entry.older = newest;
        self.newest = slot;
    }

    /// Take `slot` out of the recency list.
    fn unlink(&mut self, slot: u32) {
        let entry = &self.entries[slot as usize];
        let (newer, older) = (entry.newer, entry.older);
        if newer == NO_SLOT {
            self.newest = older;
        } else {
            self.entries[newer as usize].older = older;
        }
        if older == NO_SLOT {
            self.oldest = newer;
        } else {
            self.entries[older as usize].newer = newer;
        }
    }

    /// Put `slot`, out of the list, at its newest end.
    fn link_newest(&mut self, slot: u32) {
        let entry = &mut self.entries[slot as usize];
        entry.newer = NO_SLOT;
        entry.older = self.newest;
        if self.newest == NO_SLOT {
            self.oldest = slot;
        } else {
            self.entries[self.newest as usize].newer = slot;
        }
        self.newest = slot;
    }

    /// The keys held, newest first, read along the recency list, after
    /// checking the list against itself and the table.
    #[cfg(test)]
    fn keys(&self) -> Vec<TextKey> {
        let mut keys = Vec::new();
        let (mut slot, mut newer) = (self.newest, NO_SLOT);
        while slot != NO_SLOT {
            let entry = &self.entries[slot as usize];
            assert_eq!(entry.newer, newer, "the list links both ways");
            assert_eq!(self.slot_of(entry.key), Some(slot), "the table finds it");
            keys.push(entry.key);
            (slot, newer) = (entry.older, slot);
        }
        assert_eq!(self.oldest, newer, "the list ends at the oldest");
        assert_eq!(keys.len(), self.table.len());
        assert_eq!(keys.len(), self.entries.len());
        assert!(
            self.entries.capacity() <= self.capacity,
            "the entries never grow past the capacity"
        );
        keys
    }
}

/// In debug builds, the thread that first used the engine; every later
/// use from another thread asserts.
#[derive(Debug, Default)]
struct DebugOwner {
    #[cfg(debug_assertions)]
    thread: Option<std::thread::ThreadId>,
}

impl DebugOwner {
    #[inline]
    fn check(&mut self) {
        #[cfg(debug_assertions)]
        {
            thread_local! {
                static THIS_THREAD: std::thread::ThreadId = std::thread::current().id();
            }
            let current = THIS_THREAD.with(|id| *id);
            let owner = *self.thread.get_or_insert(current);
            assert!(
                owner == current,
                "TextEngine used from a second thread: an engine belongs to the thread that \
                 first used it"
            );
        }
    }

    /// Whether a thread has used the engine. Only a debug build keeps an
    /// owner, so only a debug test asks.
    #[cfg(all(test, debug_assertions))]
    const fn owned(&self) -> bool {
        self.thread.is_some()
    }
}

/// An owned text engine: fonts, styles and shapes for one thread, with no
/// lock.
///
/// Built from a [`FontLibrary`] ([`Self::new`]). `Send`, so it can be built
/// on one thread and handed to the thread that uses it, but not `Sync`:
/// the first thread that uses it owns it, which debug builds assert.
pub struct TextEngine {
    fonts: CosmicFontSystem,
    styles: Vec<ResolvedStyle>,
    families: Vec<FamilyState>,
    cache: ShapeCache,
    /// The styles `fonts` has matched: how font-match scans are counted.
    ledger: FontMatchLedger,
    /// Shapes made ([`Self::shape_invocations`]): a plain count, which
    /// only this engine's thread writes.
    shape_invocations: u64,
    /// The cosmic-text buffer every shape here is made in
    /// ([`TextBuffer::new_in`]), handed back after each: the next shape
    /// reuses its lines' text, attribute and layout allocations. It holds
    /// the last text shaped, its shape and its layout until the next
    /// shape, and only while that text is label-sized
    /// ([`Self::keep_scratch`]); empty, it holds nothing.
    scratch: Buffer,
    /// The library's face table and its tag, which a shape's glyphs name
    /// their faces by.
    table: Arc<FaceTable>,
    tag: u32,
    /// The faces shapes have used, sorted by face index: what ink boxes
    /// are measured with.
    faces: Vec<(u16, RasterFont)>,
    /// Each declared spec's face, as prewarm resolved it, and the glyphs
    /// its sample shape drew in that face: the ASCII template's face, and
    /// glyphs it adds to the cmap's ([`Self::prewarm_glyphs`]).
    primaries: Vec<(FontSpec, FaceKey, Vec<u16>)>,
    /// Whether [`Self::prewarm`] has run: from then on, a scan inside a
    /// shape is an undeclared style's.
    prewarmed: bool,
    /// How many styles [`Self::prepared`] registered first: the declared
    /// styles are ids `0..declared`.
    pub(crate) declared: u32,
    undeclared_scans: u32,
    /// Lookups of a style id past the table ([`Self::unknown_styles`]).
    /// A `Cell`: the engine is not `Sync`, and `&self` lookups count too.
    unknown_styles: Cell<u32>,
    /// Numeric styles registered that can wrap, which get no table
    /// ([`Self::wrapping_numeric_styles`]).
    wrapping_numeric_styles: u32,
    /// The numeric tables of the styles prewarm declared, as they land.
    numeric: NumericTables,
    /// Each glyph key's raster box, for the ink box of a shape.
    bounds: GlyphBounds,
    owner: DebugOwner,
    /// Not `Sync`: shared references would let two threads in.
    not_sync: PhantomData<Cell<()>>,
}

impl TextEngine {
    /// An engine over a clone of `library`'s fonts, whose face ids are the
    /// library's.
    #[must_use]
    pub fn new(library: &FontLibrary) -> Self {
        let (table, tag) = library.face_table();
        Self {
            table: Arc::clone(table),
            tag,
            fonts: library.font_system(),
            styles: Vec::new(),
            families: Vec::new(),
            cache: ShapeCache::new(SHAPE_CACHE_CAPACITY),
            ledger: FontMatchLedger::default(),
            shape_invocations: 0,
            scratch: Buffer::new_empty(PLACEHOLDER_METRICS),
            faces: Vec::new(),
            primaries: Vec::new(),
            prewarmed: false,
            declared: 0,
            undeclared_scans: 0,
            unknown_styles: Cell::new(0),
            wrapping_numeric_styles: 0,
            numeric: NumericTables::new(library.numeric_store(), table, tag),
            bounds: GlyphBounds::new(),
            owner: DebugOwner::default(),
            not_sync: PhantomData,
        }
    }

    /// Register `style` and return its id: the same id for an equal style.
    /// A scan of the registered styles, meant for setup and for the theme,
    /// not per tick. Resolves the style's family on first sight.
    ///
    /// # Panics
    ///
    /// Past 65,536 distinct styles.
    pub fn style(&mut self, style: &TextStyle) -> StyleId {
        self.owner.check();
        if let Some(index) = self.styles.iter().position(|known| known.style == *style) {
            return StyleId(index as u16);
        }
        let status = style
            .shape
            .family
            .map_or(FamilyStatus::Installed, |family| {
                let index = self.family_index(family);
                self.families[index].status
            });
        let Ok(id) = u16::try_from(self.styles.len()) else {
            panic!("TextEngine: more than {} styles", u16::MAX as usize + 1);
        };
        if style.shape.shaping == TextShaping::Numeric && style.shape.max_lines != 1 {
            self.wrapping_numeric_styles += 1;
            if self.wrapping_numeric_styles == 1 {
                tracing::warn!(
                    max_lines = style.shape.max_lines,
                    "a numeric style that can wrap gets no numeric table and is shaped; \
                     declare it single-line (`max_lines(1)`)"
                );
            }
        }
        self.styles.push(ResolvedStyle {
            style: *style,
            status,
            numeric: self.numeric.key_for(style),
            line_box: None,
        });
        StyleId(id)
    }

    /// The style registered as `id`, or `None` past the table (counted).
    fn resolved(&self, id: StyleId) -> Option<&ResolvedStyle> {
        let resolved = self.styles.get(id.index());
        if resolved.is_none() {
            self.unknown_styles
                .set(self.unknown_styles.get().saturating_add(1));
        }
        resolved
    }

    /// The style registered as `id`; `None` for an id past the table,
    /// which is counted ([`Self::unknown_styles`]).
    #[must_use]
    pub fn text_style(&self, id: StyleId) -> Option<&TextStyle> {
        self.resolved(id).map(|resolved| &resolved.style)
    }

    /// Whether the family of the style registered as `id` is installed;
    /// `None` for an id past the table (counted).
    #[must_use]
    pub fn family_status(&self, id: StyleId) -> Option<FamilyStatus> {
        self.resolved(id).map(|resolved| resolved.status)
    }

    /// The numeric table of the style registered as `id`, once its face's
    /// table has landed ([`Self::drain_numeric`]): for a single-line
    /// (`max_lines(1)`) numeric style ([`TextShaping::Numeric`]) with no
    /// letter spacing whose spec a prewarm declared. `None` until then, for
    /// a numeric style that can wrap (warned and counted when registered,
    /// [`Self::wrapping_numeric_styles`]), for every other style, and for an
    /// id past the table (counted): take [`Self::shape`].
    ///
    /// [`NumericFace::place`] lays an accepted string out as
    /// [`Self::shape`] lays it out with no width (`max_width_px` `None`),
    /// at the style's size times the scale. Reading the table allocates
    /// nothing and shapes nothing.
    #[inline]
    #[must_use]
    pub fn numeric(&self, id: StyleId) -> Option<&NumericFace> {
        self.resolved(id)?
            .numeric
            .and_then(|key| self.numeric.get(key))
    }

    /// Take the numeric tables proved since the last call. Call it at frame
    /// start: when nothing landed it is one load of the store's count and a
    /// compare. Returns whether a table landed.
    #[inline]
    pub fn drain_numeric(&mut self) -> bool {
        self.owner.check();
        self.numeric.pending() && self.numeric.drain()
    }

    /// The shape of `text` in the style registered as `id`, at
    /// `max_width_px` device pixels, shaped at `scale`; see
    /// [`Self::shape_style`]. `None` for an id past the table, which is
    /// counted ([`Self::unknown_styles`]) and shapes nothing.
    pub fn shape(
        &mut self,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Option<&Arc<ShapedText>> {
        // First, so a second thread asserts in debug builds whether or not
        // the id is in the table.
        self.owner.check();
        let style = self.resolved(id)?.style;
        Some(self.shape_style(text, &style, max_width_px, scale))
    }

    /// The shape of `text` in `style` at `max_width_px` whole device pixels
    /// (`None`: no width), shaped at `scale` (font size and letter spacing
    /// multiplied by it; the width is already in device pixels). A width
    /// past [`MAX_EXACT_PX`](crate::MAX_EXACT_PX) is no
    /// width.
    ///
    /// The width is whole so a measure and a paint that hand it the same
    /// pixels share one key and one shape: logical widths multiplied by a
    /// fractional scale come back an ulp off, and an ellipsis label that
    /// fits would be cut.
    ///
    /// A hit hashes the text once, takes no lock, allocates nothing and
    /// shapes nothing. A miss shapes once.
    pub fn shape_style(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> &Arc<ShapedText> {
        self.owner.check();
        let key = TextKey::scaled_px(text, style, max_width_px, scale);
        if let Some(slot) = self.cache.find(key, text, style) {
            return self.cache.get(slot);
        }
        let slot = self.shape_miss(key, text, style, scale);
        self.cache.shaped(slot)
    }

    /// One line of the style registered as `id` with no text in it, at
    /// `scale`, in device pixels: its height and baseline, as a one-line
    /// shape in that style lays them out. `None` for an id past the table
    /// (counted).
    ///
    /// Made from a shape of a short sample (`"Ag 0123456789.,-+%:()"`, the
    /// prewarm's) outside the shape cache and kept on the style for the
    /// last scale asked, so later calls at that scale read the style
    /// table: no hash, no probe, no allocation. Another scale replaces it
    /// (one engine serves one window's scale).
    pub fn line_box(&mut self, id: StyleId, scale: f32) -> Option<LineBox> {
        self.owner.check();
        let resolved = self.resolved(id)?;
        if let Some((bits, line)) = resolved.line_box
            && bits == scale.to_bits()
        {
            return Some(line);
        }
        Some(self.line_box_miss(id, scale))
    }

    #[cold]
    fn line_box_miss(&mut self, id: StyleId, scale: f32) -> LineBox {
        let style = self.styles[id.index()].style;
        let scaled = self.scaled(&style, scale);
        let buffer = TextBuffer::new_in(
            self.take_scratch(),
            &mut self.fonts,
            PREWARM_SAMPLE,
            &scaled,
            None,
            CacheKeyFlags::empty(),
        );
        self.shape_invocations += 1;
        let height = buffer.size().height;
        let line = LineBox {
            height,
            baseline: buffer.first_baseline().unwrap_or(height),
        };
        self.keep_scratch(buffer.into_buffer());
        self.styles[id.index()].line_box = Some((scale.to_bits(), line));
        line
    }

    /// The scratch buffer, for a shape to make in and hand back
    /// ([`Self::keep_scratch`]); an empty placeholder takes its place until
    /// then.
    fn take_scratch(&mut self) -> Buffer {
        std::mem::replace(&mut self.scratch, Buffer::new_empty(PLACEHOLDER_METRICS))
    }

    /// Keep `buffer` for the next shape when it is label-sized: room for
    /// at most [`SCRATCH_MAX_LINES`] lines and at most
    /// [`SCRATCH_MAX_TEXT`] bytes of text. A larger one is dropped, as
    /// every shape's buffer was before buffers were reused, and the next
    /// shape starts from the empty placeholder.
    fn keep_scratch(&mut self, buffer: Buffer) {
        let text: usize = buffer.lines.iter().map(|line| line.text().len()).sum();
        if buffer.lines.capacity() <= SCRATCH_MAX_LINES && text <= SCRATCH_MAX_TEXT {
            self.scratch = buffer;
        }
    }

    /// `style` at `scale` (font size and letter spacing multiplied by it),
    /// noting a font-match scan an undeclared style pays inside a frame.
    fn scaled(&mut self, style: &TextStyle, scale: f32) -> TextStyle {
        let mut scaled = *style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        if self.ledger.observe(&scaled) && self.prewarmed {
            self.undeclared_scans += 1;
            if self.undeclared_scans == 1 {
                tracing::warn!(
                    family = scaled.shape.family.map_or("(default)", FontFamily::name),
                    weight = scaled.shape.weight.to_numeric(),
                    "a style no prewarm declared scanned the font database inside a shape; \
                     declare it (FontSpec) so its first frame does not pay the scan"
                );
            }
        }
        scaled
    }

    #[cold]
    fn shape_miss(&mut self, key: TextKey, text: &str, style: &TextStyle, scale: f32) -> Slot {
        let scaled = self.scaled(style, scale);
        let max_width = key.width().shaping_width();
        let hinting = crate::raster::hinting(scale, scaled.font_size);
        let buffer = TextBuffer::new_in(
            self.take_scratch(),
            &mut self.fonts,
            text,
            &scaled,
            max_width,
            hinting,
        );
        self.shape_invocations += 1;
        let mut shaped = ShapedText::from_buffer(&buffer);
        self.keep_scratch(buffer.into_buffer());
        self.note_faces(&mut shaped);
        shaped.ink = self.bounds.ink_of(&shaped, &self.faces);
        if let Some(family) = scaled.shape.family {
            self.note_family(family, &shaped);
        }
        self.cache.insert(key, text, &scaled, Arc::new(shaped))
    }

    /// Prewarm one declared style ([`Self::prewarm`], in `prewarm.rs`,
    /// which reads the clock: this file reads none). `lap` is called before
    /// the scan and after each part (scan, face, plan). Returns the face,
    /// whether the engine scanned, and whether it met the face here first.
    pub(crate) fn prewarm_style(
        &mut self,
        spec: &FontSpec,
        mut lap: impl FnMut(),
    ) -> (Option<FaceKey>, bool, bool) {
        self.owner.check();
        let style = spec.text_style();
        let attrs = text_style_to_attrs(&style);
        lap();
        let scanned = self.ledger.observe(&style);
        let matches = self.fonts.get_font_matches(&attrs);
        lap();
        // The face a shape's first word takes, found as cosmic finds it:
        // the family's face, else its fallback lists. Latin text has no
        // script fallback.
        let face = FontFallbackIter::new(
            &mut self.fonts,
            &matches,
            &[&attrs.family],
            &[],
            PREWARM_SAMPLE,
            attrs.weight,
        )
        .next()
        .map(|font| FaceKey {
            id: font.id(),
            weight: attrs.weight,
        });
        // A numeric style's face is proved off this thread; its styles
        // take the table once it lands.
        if spec.shaping == TextShaping::Numeric
            && let Some(face) = face
        {
            self.numeric.declare(&self.fonts, *spec, face);
            for resolved in &mut self.styles {
                resolved.numeric = self.numeric.key_for(&resolved.style);
            }
        }
        lap();
        let buffer = TextBuffer::new_in(
            self.take_scratch(),
            &mut self.fonts,
            PREWARM_SAMPLE,
            &style,
            None,
            CacheKeyFlags::empty(),
        );
        lap();
        self.shape_invocations += 1;
        let face_first_seen = face.is_some_and(|face| {
            self.table.index_of(face.id).is_none_or(|index| {
                self.faces
                    .binary_search_by_key(&index, |(held, _)| *held)
                    .is_err()
            })
        });
        let mut shaped = ShapedText::from_buffer(&buffer);
        self.keep_scratch(buffer.into_buffer());
        self.note_faces(&mut shaped);
        if let Some(face) = face
            && !self.primaries.iter().any(|(known, ..)| known == spec)
        {
            // The glyphs the sample drew in the face, which a feature of
            // the style (a numeric style's `tnum`) may have moved off the
            // cmap's: the template takes them too.
            let mut sample: Vec<u16> = Vec::new();
            for glyph in shaped.glyph_runs.iter().flat_map(|run| &run.glyphs) {
                let layout = glyph.layout();
                if layout.font_id == face.id
                    && layout.glyph_id != 0
                    && !sample.contains(&layout.glyph_id)
                {
                    sample.push(layout.glyph_id);
                }
            }
            self.primaries.push((*spec, face, sample));
        }
        if let Some(family) = spec.family {
            self.note_family(family, &shaped);
        }
        (face, scanned, face_first_seen)
    }

    /// From now on, a scan inside a shape is an undeclared style's.
    pub(crate) fn mark_prewarmed(&mut self) {
        self.prewarmed = true;
    }

    /// Hand the engine to another thread: forget the thread that used it,
    /// so the next thread to use it owns it (debug builds; a release build
    /// keeps no owner). `&mut self` proves no other reference exists. Call
    /// it only where the calling thread will not use the engine again, as
    /// a window's engine moves from the thread that built the window to
    /// the thread that runs its frames.
    pub fn release(&mut self) {
        self.owner = DebugOwner::default();
    }

    /// The debug owner check every use of the engine makes (no-op in a
    /// release build).
    pub(crate) fn check_owner(&mut self) {
        self.owner.check();
    }

    /// Whether a thread has used the engine since it was built or last
    /// released (debug test builds only: a release build keeps no owner).
    #[cfg(all(test, debug_assertions))]
    pub(crate) const fn owned(&self) -> bool {
        self.owner.owned()
    }

    /// The declared styles [`Self::prepared`] registered: ids
    /// `0..declared`.
    pub(crate) fn declared_ids(&self) -> impl ExactSizeIterator<Item = StyleId> + use<> {
        (0..self.declared).map(|index| StyleId::at(index as u16))
    }

    /// Caret x offsets of `text` at each grapheme boundary, start and end
    /// included, read from `shaped` (`text`'s shape): no shaping. They
    /// follow the painted glyphs of the first line, letter spacing
    /// included. For a shape cut short with an ellipsis, the stops past the
    /// cut are the ellipsis's. Allocates only for text holding a paragraph
    /// separator.
    pub fn caret_stops(&self, shaped: &ShapedText, text: &str, out: &mut Vec<f32>) {
        out.clear();
        let guarded = guard_paragraph_separators(text, true);
        let line = shaped.glyph_runs.first();
        push_caret_stops(text, out, |byte_index| {
            line.map_or(0.0, |run| {
                caret_x_in_line(
                    run.glyphs.iter().map(PositionedGlyph::layout),
                    &guarded,
                    byte_index,
                )
            })
        });
    }

    /// The families this engine's styles and shapes named that no face
    /// carries, in the order first seen.
    pub fn missing_families(&self) -> impl Iterator<Item = FontFamily> + '_ {
        self.families
            .iter()
            .filter(|state| state.status == FamilyStatus::Missing)
            .map(|state| state.family)
    }

    /// The face cosmic-text shaped a missing `family` in, once a shape in
    /// it drew a glyph.
    #[must_use]
    pub fn fallback_face(&self, family: FontFamily) -> Option<&str> {
        self.families
            .iter()
            .find(|state| state.family == family)
            .and_then(|state| state.fallback.as_deref())
    }

    /// Shapes made: one per shape-cache or line-box miss and one per
    /// style prewarmed, and an ellipsis search is one.
    #[must_use]
    pub const fn shape_invocations(&self) -> u64 {
        self.shape_invocations
    }

    /// Shape plans this engine's font system built: one each time a shape
    /// used a face, script and features whose plan it did not hold. After
    /// [`Self::prewarm`], a declared style builds none.
    #[cfg(test)]
    pub(crate) const fn shape_plans_built(&self) -> u64 {
        self.fonts.shape_plans_built()
    }

    /// Shapes the cache evicted to make room for others: a label whose
    /// shape was evicted shapes again on its next measure or paint, in a
    /// frame that may change no text (a resize drag's new widths).
    #[must_use]
    pub const fn evictions(&self) -> u64 {
        self.cache.evictions
    }

    /// Font-match scans shapes made after [`Self::prewarm`]: styles no
    /// declaration named, each of which paid a scan inside a shape. The
    /// first is warned about. cosmic-text's match cache clears itself at
    /// 256 keys, and the next miss of a declared style then scans again:
    /// it is counted here and warned as undeclared too, so the count is of
    /// in-frame scans, not strictly of undeclared styles.
    #[must_use]
    pub const fn undeclared_scans(&self) -> u32 {
        self.undeclared_scans
    }

    /// Lookups of a style id past this engine's table, which answered
    /// `None` ([`Self::shape`], [`Self::line_box`], [`Self::text_style`],
    /// [`Self::family_status`], [`Self::numeric`]). A caller that draws or
    /// measures nothing for one also asserts in debug builds.
    #[must_use]
    pub fn unknown_styles(&self) -> u32 {
        self.unknown_styles.get()
    }

    /// Numeric styles registered with `max_lines` other than 1: each gets
    /// no numeric table and is shaped; the first is warned about.
    #[must_use]
    pub const fn wrapping_numeric_styles(&self) -> u32 {
        self.wrapping_numeric_styles
    }

    /// What `style`'s ASCII template keys share at `scale`
    /// ([`Self::prewarm_glyphs`]): the face its prewarm resolved, the
    /// weight it asked for, the size a shape at `scale` gives (the same
    /// product [`Self::scaled`] takes), cosmic-text's synthesized italic
    /// rule and the hinting flag of the scale and that size
    /// ([`crate::raster::hinting`]). `None` when prewarm resolved no face
    /// for it, or the size is not a positive finite number (no key has
    /// it: [`crate::GlyphKey::from_bits`]).
    pub(crate) fn template_key(&self, style: &TextStyle, scale: f32) -> Option<TemplateKey> {
        let size = style.font_size * scale;
        if !(size.is_finite() && size > 0.0) {
            return None;
        }
        let spec = FontSpec::of(style);
        let face = self.primaries.iter().find(|(known, ..)| *known == spec)?.1;
        Some(TemplateKey {
            tag: self.tag,
            face: self.table.index_of(face.id)?,
            id: face.id,
            weight: face.weight,
            size_bits: size.to_bits(),
            flags: NumericKey::of(&self.fonts, face, spec.style).flags
                | crate::raster::hinting(scale, size),
        })
    }

    /// Fill `out` with the glyphs of the template characters in
    /// `template`'s face ([`template_glyphs_of`] over its cmap), then the
    /// glyphs the samples of `specs` drew in it that the cmap did not give
    /// (a numeric style's tabular figures), each glyph once. Opens the
    /// face if no shape had; `out` is left empty if it does not open.
    pub(crate) fn template_glyphs(
        &mut self,
        template: &TemplateKey,
        specs: &[FontSpec],
        out: &mut Vec<u16>,
    ) {
        out.clear();
        let at = match self
            .faces
            .binary_search_by_key(&template.face, |(held, _)| *held)
        {
            Ok(at) => at,
            Err(at) => {
                let Some(font) = self.fonts.get_font(template.id, template.weight) else {
                    return;
                };
                self.faces.insert(at, (template.face, RasterFont(font)));
                at
            }
        };
        let charmap = self.faces[at].1.as_swash().charmap();
        template_glyphs_of(|c| charmap.map(c), out);
        for (_, _, sample) in self
            .primaries
            .iter()
            .filter(|(spec, face, _)| specs.contains(spec) && face.id == template.id)
        {
            for &glyph in sample {
                if !out.contains(&glyph) {
                    out.push(glyph);
                }
            }
        }
    }

    /// The faces shapes have used, by face index.
    #[cfg(test)]
    pub(crate) fn held_faces(&self) -> &[(u16, RasterFont)] {
        &self.faces
    }

    /// The face `key` names, if a shape has used it.
    #[cfg(test)]
    pub(crate) fn font_of(&self, key: crate::GlyphKey) -> Option<&RasterFont> {
        self.faces
            .binary_search_by_key(&key.face_index(), |(face, _)| *face)
            .ok()
            .map(|at| &self.faces[at].1)
    }

    /// Name each of `shaped`'s glyphs' faces by its index in the face
    /// table, and its runs by the table's tag, so its keys need no lookup
    /// when it is painted; and open the faces it drew with that the engine
    /// had not seen, for ink boxes. A shape's work, once: one table lookup
    /// per change of face along the glyphs.
    fn note_faces(&mut self, shaped: &mut ShapedText) {
        let mut last: Option<(fontdb::ID, u16)> = None;
        for run in &mut shaped.glyph_runs {
            run.tag = self.tag;
            for glyph in &mut run.glyphs {
                let (id, weight) = (glyph.layout().font_id, glyph.layout().font_weight);
                let index = match last {
                    Some((seen, index)) if seen == id => index,
                    _ => {
                        let index = self.table.index_of(id);
                        debug_assert!(index.is_some(), "a face the library's table holds");
                        let index = index.unwrap_or(NO_FACE);
                        if index != NO_FACE
                            && let Err(at) =
                                self.faces.binary_search_by_key(&index, |(held, _)| *held)
                            && let Some(font) = self.fonts.get_font(id, weight)
                        {
                            self.faces.insert(at, (index, RasterFont(font)));
                        }
                        last = Some((id, index));
                        index
                    }
                };
                glyph.set_face(index);
            }
        }
    }

    /// Report a missing `family` once per engine, naming the face its first
    /// glyph was drawn in.
    fn note_family(&mut self, family: FontFamily, shaped: &ShapedText) {
        let index = self.family_index(family);
        let state = &mut self.families[index];
        if state.status == FamilyStatus::Installed || state.fallback.is_some() {
            return;
        }
        let Some(glyph) = shaped.glyph_runs.iter().flat_map(|run| &run.glyphs).next() else {
            return;
        };
        let face = self.fonts.db().face(glyph.layout().font_id).map_or_else(
            || String::from("an unknown face"),
            |face| {
                face.families
                    .first()
                    .map_or_else(|| face.post_script_name.clone(), |(name, _)| name.clone())
            },
        );
        tracing::warn!(
            family = family.name(),
            fallback = face.as_str(),
            "font family not installed; its text is shaped in a fallback face"
        );
        state.fallback = Some(face);
        state.reports += 1;
    }

    /// `family`'s slot, resolved against the font database on first sight.
    fn family_index(&mut self, family: FontFamily) -> usize {
        if let Some(index) = self
            .families
            .iter()
            .position(|state| state.family == family)
        {
            return index;
        }
        self.families.push(FamilyState {
            family,
            status: family_status(self.fonts.db(), family),
            fallback: None,
            reports: 0,
        });
        self.families.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextCounters;
    use crate::buffer_cache::PhysicalPositionedGlyph;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled, tuffy};
    use crate::style::TextOverflow;
    use kui_types::Color;

    fn shapes(engine: &TextEngine) -> u64 {
        engine.shape_invocations()
    }

    /// A fresh shape of `text` in `style` at `scale` and `width` device
    /// pixels, bypassing every cache.
    fn fresh(
        library: &FontLibrary,
        text: &str,
        style: &TextStyle,
        scale: f32,
        width: Option<f32>,
    ) -> ShapedText {
        fresh_in(&mut library.font_system(), text, style, scale, width)
    }

    /// [`fresh`] in `fonts`, shaped as the engine shapes it: its glyphs
    /// carry the hinting flag of the scale and the size (F-305).
    fn fresh_in(
        fonts: &mut cosmic_text::FontSystem,
        text: &str,
        style: &TextStyle,
        scale: f32,
        width: Option<f32>,
    ) -> ShapedText {
        let scaled = at_scale(style, scale);
        let hinting = crate::raster::hinting(scale, scaled.font_size);
        ShapedText::from_buffer(&TextBuffer::with_flags(
            fonts, text, &scaled, width, hinting,
        ))
    }

    fn physical_glyphs(shaped: &ShapedText) -> Vec<PhysicalPositionedGlyph> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| {
                run.glyphs
                    .iter()
                    .map(|glyph| glyph.physical((0.0, run.line_y)))
            })
            .collect()
    }

    fn assert_same_layout(served: &ShapedText, fresh: &ShapedText, what: &str) {
        assert_eq!(served.size, fresh.size, "{what}: size");
        assert_eq!(served.first_baseline, fresh.first_baseline, "{what}");
        assert_eq!(served.last_baseline, fresh.last_baseline, "{what}");
        assert_eq!(
            physical_glyphs(served),
            physical_glyphs(fresh),
            "{what}: glyphs"
        );
    }

    /// The cache counts the shapes it drops to make room, and a dropped
    /// shape is made again. A shape put under a key the cache holds already
    /// replaces it and is not counted ([`a_hit_compares_content`]).
    #[test]
    fn evicted_shapes_are_counted_and_shaped_again() {
        let mut engine = TextEngine::new(&tuffy());
        engine.cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = engine.style(&TextStyle::default());
        for text in ["one", "two", "three"] {
            engine.shape(text, style, None, 1.0).expect("a known style");
        }
        assert_eq!(engine.evictions(), 1, "\"one\" made room");
        let made = shapes(&engine);
        engine
            .shape("three", style, None, 1.0)
            .expect("a known style");
        assert_eq!((shapes(&engine), engine.evictions()), (made, 1), "a hit");
        engine
            .shape("one", style, None, 1.0)
            .expect("a known style");
        assert_eq!(
            (shapes(&engine), engine.evictions()),
            (made + 1, 2),
            "shaped again, and \"two\" out"
        );
    }

    #[test]
    fn the_engine_is_send_and_not_sync() {
        fn send<T: Send>() {}
        send::<TextEngine>();
        // Ambiguous, so this does not compile, once `TextEngine: Sync`.
        trait AmbiguousIfSync<A> {
            fn some_item() {}
        }
        impl<T: ?Sized> AmbiguousIfSync<()> for T {}
        impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
        <TextEngine as AmbiguousIfSync<_>>::some_item();
    }

    /// A label-sized shape's buffer is kept for the next shape; a large
    /// text's is dropped, so its memory does not stay with the engine.
    #[test]
    fn a_large_text_does_not_stay_in_the_scratch_buffer() {
        let mut engine = TextEngine::new(&tuffy());
        let style = TextStyle::default();
        let kept = |engine: &TextEngine| engine.scratch.lines.capacity() > 0;
        engine.shape_style("a label", &style, None, 1.0);
        assert!(kept(&engine), "anchor: a label's buffer is kept");
        let lines = "line\n".repeat(100);
        engine.shape_style(&lines, &style, None, 1.0);
        assert!(!kept(&engine), "a 100-line text's buffer is dropped");
        engine.shape_style("a second label", &style, None, 1.0);
        assert!(kept(&engine), "anchor: kept again");
        let long = "x".repeat(SCRATCH_MAX_TEXT + 1);
        engine.shape_style(&long, &style, None, 1.0);
        assert!(!kept(&engine), "a long line's buffer is dropped");
        let at_bound = "y".repeat(SCRATCH_MAX_TEXT);
        engine.shape_style(&at_bound, &style, None, 1.0);
        assert!(kept(&engine), "a line at the bound is kept");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_second_thread_trips_the_owner_check() {
        let library = tuffy();
        let mut other = TextEngine::new(&library);
        let past = other.style(&TextStyle::default());
        // Built here and first used on another thread: that thread owns it.
        let mut engine = TextEngine::new(&library);
        let mut engine = std::thread::spawn(move || {
            let _ = engine.shape_style("first", &TextStyle::default(), None, 1.0);
            engine
        })
        .join()
        .expect("the first user may be any thread");
        let trips = |engine: &mut TextEngine, use_it: &dyn Fn(&mut TextEngine)| {
            let second = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| use_it(engine)));
            let payload = second.expect_err("a second thread asserts");
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or_default()
                .to_owned();
            assert!(message.contains("second thread"), "{message}");
        };
        trips(&mut engine, &|engine| {
            let _ = engine.shape_style("second", &TextStyle::default(), None, 1.0);
        });
        // An id past this engine's table asserts too, before it is looked up.
        trips(&mut engine, &|engine| {
            let _ = engine.shape("second", past, None, 1.0);
        });
        assert_eq!(engine.unknown_styles(), 0, "the check comes first");
    }

    #[test]
    fn an_owned_engine_shapes_with_no_lock() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = engine.style(&TextStyle::default());
        let before = TextCounters::this_thread();
        for round in 0..2 {
            for index in 0..500 {
                let text = format!("PX {:.2}", index as f64 * 0.37);
                let _ = engine.shape(&text, style, Some(200), 1.0);
            }
            assert_eq!(
                shapes(&engine),
                500,
                "round {round}: the second is all hits"
            );
        }
        let work = TextCounters::this_thread().since(before);
        assert_eq!(work.shape_invocations, 500, "the thread counter is live");
    }

    #[test]
    fn a_served_shape_equals_a_fresh_shape_at_the_requested_width() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let text = "AAPL 187.42 and a tail that wraps";
        for style in [
            TextStyle::default(),
            TextStyle::default().letter_spacing(0.75),
            TextStyle::default()
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
            TextStyle::default().single_line(),
            TextStyle::default().numeric(),
        ] {
            let natural = engine.shape_style(text, &style, None, 1.0).size.width;
            for width in [
                natural,
                natural + 37.0,
                natural - 1.0,
                natural / 2.0,
                0.0,
                natural,
            ] {
                for scale in [1.0, 2.0] {
                    let px = (width * scale) as u32;
                    let served = Arc::clone(engine.shape_style(text, &style, Some(px), scale));
                    let reference = fresh(&library, text, &style, scale, Some(px as f32));
                    assert_same_layout(&served, &reference, &format!("{style:?} {width} x{scale}"));
                }
            }
        }
    }

    #[test]
    fn a_label_that_fits_is_one_entry_for_every_width() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default();
        let first = Arc::clone(engine.shape_style("label 7", &style, Some(400), 1.0));
        for step in 0..100 {
            let served = engine.shape_style("label 7", &style, Some(401 + step), 1.0);
            assert!(Arc::ptr_eq(served, &first));
        }
        assert_eq!(shapes(&engine), 1);
        assert_eq!(engine.cache.table.len(), 1);
        // A hit compares the text, not only its hash.
        let other = engine.shape_style("label 8", &style, Some(400), 1.0);
        assert!(!Arc::ptr_eq(other, &first));
        assert_eq!(shapes(&engine), 2);
    }

    /// A hit compares the text, not only its key: the same key with other
    /// text stands for a hash collision, which no two real texts can be
    /// made to stage. The key's own slot and the `Unbounded` slot a
    /// fitting bounded request is served from both compare it. A shape
    /// stored under a held key replaces that entry in place, even in a full
    /// cache: no second entry, no eviction counted, and the entry is the
    /// newest.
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
        assert_eq!(
            cache.keys(),
            [beta, unbounded],
            "anchor: full, alpha oldest"
        );
        let omega = Arc::new(fresh(&library, "omega", &style, 1.0, None));
        assert_eq!(
            cache.insert(unbounded, "omega", &style, Arc::clone(&omega)),
            slot
        );
        assert_eq!(
            (cache.keys(), cache.evictions),
            (vec![unbounded, beta], 0),
            "replaced in place, and the newest"
        );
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
        let unbounded = key(None);
        let entries = &cache.entries;
        let bucket = cache
            .table
            .find(unbounded.lane_hash(), |bucket| {
                entries[usize::from(bucket.slot)].key == unbounded
            })
            .expect("held");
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

    /// A hit marks its shape used, so the next one out is the least
    /// recently used, not the oldest made.
    #[test]
    fn a_hit_keeps_its_shape_in_the_cache() {
        let mut engine = TextEngine::new(&tuffy());
        engine.cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = engine.style(&TextStyle::default());
        let mut made = Vec::new();
        for text in ["one", "two", "one", "three", "one", "two"] {
            engine.shape(text, style, None, 1.0).expect("a known style");
            made.push(shapes(&engine));
        }
        let first = made[0];
        assert_eq!(
            made,
            [first, first + 1, first + 1, first + 2, first + 2, first + 3],
            "\"one\" stays through \"three\", and \"two\" left for it"
        );
        assert_eq!(engine.evictions(), 2);
    }

    /// The cache against a plain list, newest first, over long mixes of
    /// hits and misses: the same shapes held in the same order, and the
    /// same count of evictions. Room for one entry, then three, then 100 in
    /// a table that starts with room for none, so it grows and, crowded
    /// with tombstones, rehashes: its hasher runs.
    #[test]
    fn the_cache_drops_the_least_recently_used() {
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let key = |text: &str| TextKey::scaled_px(text, &style, None, 1.0);
        // Room, the table's starting room, texts and lookups.
        for (room, table, count, lookups) in [
            (1, TABLE_ROOM, 3, 200),
            (3, 3 * TABLE_ROOM, 6, 600),
            (100, 0, 300, 6_000),
        ] {
            let texts: Vec<String> = (0..count).map(|index| format!("t{index}")).collect();
            let capacity = NonZeroU16::new(room as u16).expect("nonzero");
            let mut cache = ShapeCache::with_table(capacity, table);
            let mut list: std::collections::VecDeque<&str> = std::collections::VecDeque::new();
            let (mut evictions, mut hits) = (0_u64, 0_u32);
            let mut seed = 0x2545_f491_u32;
            for _ in 0..lookups {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let text = texts[(seed >> 16) as usize % texts.len()].as_str();
                if let Some(slot) = cache.find(key(text), text, &style) {
                    let _ = cache.get(slot);
                    hits += 1;
                } else {
                    cache.insert(key(text), text, &style, Arc::clone(&shaped));
                }
                if let Some(at) = list.iter().position(|held| *held == text) {
                    list.remove(at);
                } else if list.len() == room {
                    list.pop_back();
                    evictions += 1;
                }
                list.push_front(text);
                let expected: Vec<TextKey> = list.iter().map(|text| key(text)).collect();
                assert_eq!(cache.keys(), expected, "room {room}");
                assert_eq!(cache.evictions, evictions, "room {room}");
            }
            assert!(
                u64::from(hits) * 10 > lookups && evictions * 10 > lookups,
                "anchor: room {room}: both paths ran often ({hits} hits, {evictions} evictions)"
            );
        }
    }

    /// The cache at the engine's capacity under steady misses, each one
    /// evicting: how often its table rehashes and what an insert costs,
    /// the rehashing inserts' own cost with it. The table's room
    /// ([`HashTable::capacity`]: its keys plus the inserts it has room
    /// for) moves by at most one across an insert that does not rehash: an
    /// eviction that leaves a tombstone takes one off, an insert into a
    /// tombstone puts one back. A rehash, in place or growing, clears the
    /// tombstones and gives the table all its room again, thousands more.
    /// The table made with room for four keys per entry is the engine's;
    /// the one made with room for its capacity shows what that room buys.
    /// Timing, so ignored: run it in release with `--ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn a_full_cache_rehashes_rarely() {
        use std::fmt::Write as _;
        use std::time::Instant;

        const MISSES: usize = 6_000_000;
        let library = tuffy();
        let style = TextStyle::default();
        let shaped = Arc::new(fresh(&library, "any", &style, 1.0, None));
        let capacity = SHAPE_CACHE_CAPACITY;
        let entries = capacity.get() as usize;
        for (name, room) in [
            ("room for 4x", entries * TABLE_ROOM),
            ("room for 1x", entries),
        ] {
            let mut cache = ShapeCache::with_table(capacity, room);
            let mut text = String::new();
            let mut tick = 0_u64;
            let mut next = |text: &mut String| {
                tick += 1;
                text.clear();
                write!(text, "t{tick}").expect("a String");
                TextKey::scaled_px(text.as_str(), &style, None, 1.0)
            };
            while cache.evictions == 0 {
                let key = next(&mut text);
                cache.insert(key, &text, &style, Arc::clone(&shaped));
            }
            let start_bytes = cache.table.allocation_size();
            let mut times = Vec::with_capacity(MISSES);
            let mut rehashes: Vec<(usize, u32)> = Vec::new();
            for miss in 0..MISSES {
                let key = next(&mut text);
                let shape = Arc::clone(&shaped);
                let room_before = cache.table.capacity();
                let started = Instant::now();
                cache.insert(key, &text, &style, shape);
                let time = u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX);
                if cache.table.capacity() > room_before + 1 {
                    rehashes.push((miss, time));
                }
                times.push(time);
            }
            assert_eq!(
                cache.evictions,
                MISSES as u64 + 1,
                "anchor: every miss evicts"
            );
            if room == entries {
                assert!(
                    !rehashes.is_empty(),
                    "anchor: a table with room for only its capacity rehashes"
                );
            }
            times.sort_unstable();
            let at = |permille: usize| times[(times.len() - 1) * permille / 1_000];
            let gaps: Vec<usize> = rehashes
                .windows(2)
                .map(|pair| pair[1].0 - pair[0].0)
                .collect();
            let gap = if gaps.is_empty() {
                "n/a".to_owned()
            } else {
                format!("{}", gaps.iter().sum::<usize>() / gaps.len())
            };
            let costs: Vec<u32> = rehashes.iter().map(|&(_, time)| time).collect();
            println!(
                "{name}: {} rehashes in {MISSES} misses (first at miss {:?}, every {gap} after), \
                 table {start_bytes} -> {} bytes; insert median {} ns, p99 {} ns, \
                 p99.9 {} ns, max {} ns; rehashing inserts (ns): {:?}",
                rehashes.len(),
                rehashes.first().map(|&(miss, _)| miss),
                cache.table.allocation_size(),
                at(500),
                at(990),
                at(999),
                times[times.len() - 1],
                &costs[..costs.len().min(8)],
            );

            // A clock read per insert costs about a timer tick (42 ns) on
            // its own, as much as the insert: time inserts in batches, the
            // keys made before each batch, for what an insert costs.
            const BATCH: usize = 1_024;
            let mut per_insert = Vec::with_capacity(1_000);
            for _ in 0..1_000 {
                let batch: Vec<(TextKey, String)> = (0..BATCH)
                    .map(|_| (next(&mut text), text.clone()))
                    .collect();
                let started = Instant::now();
                for (key, text) in &batch {
                    cache.insert(*key, text, &style, Arc::clone(&shaped));
                }
                per_insert.push(started.elapsed().as_nanos() as f64 / BATCH as f64);
            }
            per_insert.sort_by(f64::total_cmp);
            println!(
                "{name}: an insert in batches of {BATCH}: {:.1} ns median, {:.1} ns p99 \
                 (1,000 batches)",
                per_insert[500], per_insert[990],
            );
        }
    }

    /// Every line of these fits the width and none wraps, so only the
    /// ellipsis search's own test, a positive width and at most `max_lines`
    /// lines, tells the unbounded shape from the shape at the width: the
    /// search cuts three source lines to two, and an empty line to nothing
    /// at zero width. The unbounded shape of the three lines is cut too (it
    /// keeps its two-line budget with no width), and a cut shape is never
    /// shared: the width's own search decides.
    #[test]
    fn a_multi_line_ellipsis_label_the_search_would_cut_is_not_shared() {
        let library = tuffy();
        let style = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        for (text, width, cut) in [("one\ntwo\nthree", 400, true), ("\n", 0, false)] {
            let mut engine = TextEngine::new(&library);
            let unbounded = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            assert!(
                !unbounded.fit.wrapped
                    && unbounded.fit.truncated == cut
                    && unbounded.fit.untracked_width <= width as f32,
                "anchor: {text:?} fits {width} unwrapped: {:?}",
                unbounded.fit
            );
            let reference = fresh(&library, text, &style, 1.0, Some(width as f32));
            assert!(
                reference.fit.truncated,
                "anchor: the search cuts {text:?} at {width}"
            );
            let made = shapes(&engine);
            let served = Arc::clone(engine.shape_style(text, &style, Some(width), 1.0));
            assert_same_layout(&served, &reference, &format!("{text:?} at {width}"));
            assert_eq!(shapes(&engine), made + 1, "{text:?} at {width}");
        }
    }

    /// Right-to-left lines are anchored at the width, so a right-to-left
    /// shape is never shared with another width, even one it fits.
    #[test]
    fn right_to_left_text_is_never_shared_across_widths() {
        const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default();
        let wide = Arc::clone(engine.shape_style(HEBREW, &style, Some(400), 1.0));
        assert!(wide.fit.rtl, "anchor: the text is right-to-left");
        assert!(
            wide.fit.untracked_width <= 300.0,
            "anchor: it fits 300 too: {:?}",
            wide.fit
        );
        let served = Arc::clone(engine.shape_style(HEBREW, &style, Some(300), 1.0));
        assert_eq!(shapes(&engine), 2, "shaped again at 300");
        let reference = fresh(&library, HEBREW, &style, 1.0, Some(300.0));
        assert_same_layout(&served, &reference, "rtl at 300");
        // The glyphs are placed from the width: the shape at 400 is not
        // the shape at 300.
        assert!(
            !physical_glyphs(&served).is_empty(),
            "anchor: it has glyphs"
        );
        assert_ne!(physical_glyphs(&wide), physical_glyphs(&served));
    }

    #[test]
    fn style_ids_name_one_style_each() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default();
        let id = engine.style(&base);
        assert_eq!(engine.style(&base), id, "an equal style is the same id");
        let red = engine.style(&base.color(Color::RED));
        assert_ne!(red, id, "a paint field is part of the style");
        assert_eq!(
            engine.text_style(red).map(|style| style.color),
            Some(Color::RED)
        );
        assert_eq!((id.index(), red.index()), (0, 1), "dense");
        let by_id = Arc::clone(
            engine
                .shape("AAPL", id, None, 1.0)
                .expect("a registered id"),
        );
        assert!(Arc::ptr_eq(
            engine.shape_style("AAPL", &base, None, 1.0),
            &by_id
        ));
        assert!(
            Arc::ptr_eq(
                engine.shape("AAPL", red, None, 1.0).expect("registered"),
                &by_id
            ),
            "colour does not change a shape"
        );
        assert_eq!(shapes(&engine), 1);
    }

    #[test]
    fn engines_from_one_library_agree_on_face_ids() {
        let faces = |first: &'static [u8], second: &'static [u8]| {
            let library = bundled()
                .font_data(first)
                .font_data(second)
                .font_data(PLEX_ITALIC)
                .default_family("Tuffy")
                .build();
            let ids = |engine: &mut TextEngine| -> Vec<fontdb::ID> {
                [
                    TextStyle::default(),
                    TextStyle::default().font_family("IBM Plex Sans"),
                ]
                .iter()
                .flat_map(|style| {
                    let shaped = engine.shape_style("AAPL 123.45", style, None, 1.0);
                    physical_glyphs(shaped)
                        .into_iter()
                        .map(|glyph| glyph.cache_key.font_id)
                })
                .collect()
            };
            let one = ids(&mut TextEngine::new(&library));
            let two = ids(&mut TextEngine::new(&library));
            (library, one, two)
        };
        let (library, one, two) = faces(TUFFY, PLEX);
        assert_eq!(one, two, "two engines, one library");
        let names: Vec<_> = one
            .iter()
            .map(|id| {
                library
                    .db
                    .face(*id)
                    .expect("a library face")
                    .post_script_name
                    .clone()
            })
            .collect();
        assert!(names.iter().any(|name| name.contains("Tuffy")), "{names:?}");
        assert!(
            names.iter().any(|name| name.contains("IBMPlex")),
            "{names:?}"
        );
        // Control: a library that loaded the faces in another order gives
        // them other ids, so equal ids are not a given.
        let (_, swapped, _) = faces(PLEX, TUFFY);
        assert_ne!(one, swapped);
    }

    #[test]
    fn a_missing_family_is_reported_once() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let jetbrains = TextStyle::default().font_family("JetBrains Mono");
        let id = engine.style(&jetbrains);
        assert_eq!(engine.family_status(id), Some(FamilyStatus::Missing));
        let installed = engine.style(&TextStyle::default().font_family("Tuffy"));
        assert_eq!(
            engine.family_status(installed),
            Some(FamilyStatus::Installed)
        );
        let missing: Vec<_> = engine.missing_families().collect();
        assert_eq!(
            missing,
            [FontFamily::intern("JetBrains Mono")],
            "listed before any shape"
        );
        assert_eq!(
            engine.fallback_face(missing[0]),
            None,
            "named by the first shape"
        );

        let _ = engine.shape("", id, None, 1.0);
        for index in 0..10 {
            let text = format!("AAPL {index}.45");
            let served = Arc::clone(engine.shape(&text, id, None, 1.0).expect("registered"));
            let reference = fresh(&library, &text, &TextStyle::default(), 1.0, None);
            assert_same_layout(&served, &reference, "the shape is the fallback's");
        }
        let _ = engine.shape("AAPL 1", installed, None, 1.0);
        let state = &engine.families[0];
        assert_eq!(state.reports, 1, "one report per engine");
        assert_eq!(engine.fallback_face(missing[0]), Some("Tuffy"));
        assert_eq!(engine.missing_families().count(), 1);
    }

    #[test]
    fn caret_stops_need_no_shape() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();
        let mut stops = Vec::new();
        for (text, style) in [
            ("e\u{301}b caret", TextStyle::default()),
            ("ab\u{2029}cd", TextStyle::default().max_lines(1)),
            ("ab\u{2029}cd", TextStyle::default()),
            ("", TextStyle::default()),
        ] {
            let shaped = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            let before = (shapes(&engine), TextCounters::this_thread());
            engine.caret_stops(&shaped, text, &mut stops);
            assert_eq!(shapes(&engine), before.0, "{text:?}");
            assert_eq!(
                TextCounters::this_thread().since(before.1),
                TextCounters::default()
            );
            let buffer = TextBuffer::new(&mut fonts, text, &style, None).caret_offsets(text);
            assert_eq!(stops, buffer, "{text:?}: the buffer's own stops");
        }
        // Tracked text: a stop sits at the end of the glyph before it, so
        // stop `i` moves by the `i - 1` gaps before that glyph.
        let text = "caret 12";
        let plain = Arc::clone(engine.shape_style(text, &TextStyle::default(), None, 1.0));
        let mut untracked = Vec::new();
        engine.caret_stops(&plain, text, &mut untracked);
        let tracked = TextStyle::default().letter_spacing(0.75);
        let tracked = Arc::clone(engine.shape_style(text, &tracked, None, 1.0));
        engine.caret_stops(&tracked, text, &mut stops);
        assert_eq!((stops.len(), untracked.len()), (9, 9));
        for (index, (ours, plain)) in stops.iter().zip(&untracked).enumerate() {
            let expected = plain + 0.75 * index.saturating_sub(1) as f32;
            assert!(
                (ours - expected).abs() < 1e-3,
                "stop {index}: {ours} against {expected}"
            );
        }
        // The measured width is the end stop rounded up to a whole pixel.
        assert_eq!(tracked.width(), stops[8].ceil());
        assert!(
            stops[8] > untracked[8] + 5.0,
            "anchor: tracking moved the end"
        );
        // A shape of other text: its first cluster (`é`, two bytes) ends
        // inside the caller's `é`, so the stop takes the cluster's edge.
        let other = Arc::clone(engine.shape_style("\u{e9}a", &TextStyle::default(), None, 1.0));
        engine.caret_stops(&other, "a\u{e9}b", &mut stops);
        assert_eq!(stops.len(), 4);
        assert_eq!(stops[1], stops[0], "byte 1 takes the first cluster's edge");
        assert!(stops[2] > stops[1]);
    }

    /// A shape names each glyph's face by its table index under the
    /// library's tag, whatever order the engine met the faces in (Plex,
    /// the table's second face, first), and the engine opens each face
    /// once, for ink boxes.
    #[test]
    fn a_shape_names_its_faces_by_table_index() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let (table, tag) = library.face_table();
        let mut engine = TextEngine::new(&library);
        assert!(engine.faces.is_empty());
        let plex = TextStyle::default().font_family("IBM Plex Sans");
        let _ = engine.shape_style("AAPL", &plex, None, 1.0);
        let _ = engine.shape_style("MSFT", &plex, None, 1.0);
        assert_eq!(engine.faces.len(), 1, "one face");
        let mut shapes = vec![Arc::clone(engine.shape_style("MSFT", &plex, None, 1.0))];
        shapes.push(Arc::clone(engine.shape_style(
            "AAPL",
            &TextStyle::default(),
            None,
            1.0,
        )));
        assert_eq!(engine.faces.len(), 2, "a second face");
        assert_eq!(
            table.index_of(shapes[0].glyph_runs()[0].glyphs[0].layout().font_id),
            Some(1),
            "anchor: Plex is the table's second face"
        );
        let mut seen = Vec::new();
        for shaped in shapes {
            for run in shaped.displayed_runs() {
                assert_eq!(run.tag, tag);
                for (glyph, (key, _)) in run.glyphs.iter().zip(run.located()) {
                    let id = glyph.layout().font_id;
                    assert_eq!(table.id_of(key.face_index()), Some(id));
                    assert_eq!(key.library_tag(), library.library_tag());
                    if !seen.contains(&key.face_index()) {
                        seen.push(key.face_index());
                    }
                }
            }
        }
        assert_eq!(seen.len(), 2, "two faces, two indices");
    }

    /// Plex Sans alone: its digits share one advance, so digit words sum
    /// to whole pixels often, where cosmic-text's word sums and the glyph
    /// chain fall either side of one.
    fn plex() -> FontLibrary {
        bundled()
            .font_data(PLEX)
            .default_family("IBM Plex Sans")
            .build()
    }

    /// Strings of digit words, the kind whose two sums disagree.
    fn digit_words() -> Vec<String> {
        let mut texts = Vec::new();
        for seed in 0_u32..240 {
            let mut text = String::new();
            let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(17);
            for word in 0..(2 + seed % 3) {
                if word > 0 {
                    text.push(' ');
                }
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                for _ in 0..=((state >> 16) % 4) {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    text.push(char::from(b'0' + ((state >> 16) % 10) as u8));
                }
            }
            texts.push(text);
        }
        texts
    }

    /// Shapes whose cosmic-text line width lands past the next whole pixel
    /// of their glyph edge, found by a search over 267,720 shapes (sizes
    /// 8 to 32 px by quarters, ten scales): a width taken from the edge
    /// alone wraps each of them.
    const PAST_THE_EDGE: [(&str, f32, f32); 4] = [
        ("12.5% 100% 12.5% 100%", 8.75, 1.25),
        ("12.5% 187.42 12.5% 187.42", 20.0, 1.0),
        ("12.5% 187.42 12.5% 187.42", 14.0, 2.0),
        ("12.5% 3.14159 12.5% 3.14159", 20.0, 1.0),
    ];

    /// `style` as the engine shapes it at `scale`.
    fn at_scale(style: &TextStyle, scale: f32) -> TextStyle {
        let mut scaled = *style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        scaled
    }

    /// A shape's keys carry the hinting flag of its scale and size
    /// (F-305): hinted below 1.5x up to 24 device px, unhinted from 1.5x
    /// or past 24 px; 20 px at 1.25x is 25 device px, so unhinted. One size
    /// in device pixels at two scales is two shapes: 10 px at 2x is
    /// unhinted where 20 px at 1x, shaped first, is hinted.
    #[test]
    fn a_shape_s_keys_carry_the_hinting_of_its_scale_and_size() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        let text = "Ag 187.42";
        for (size, scale, unhinted) in [
            (13.0, 1.0, false),
            (13.0, 2.0, true),
            (32.0, 1.0, true),
            (20.0, 1.0, false),
            (10.0, 2.0, true),
            (20.0, 1.25, true),
            (19.0, 1.25, false),
        ] {
            // cosmic-text's basic shaper copies the attrs' flags as its
            // advanced one does.
            let style = TextStyle::default().font_size(size);
            for style in [style, style.shaping(TextShaping::Basic)] {
                let case = format!("{size} px at {scale}x, {:?}", style.shape.shaping);
                let shaped = engine.shape_style(text, &style, None, scale);
                let mut keys = 0;
                for run in shaped.displayed_runs() {
                    for (key, _) in run.located() {
                        assert_eq!(
                            key.flags()
                                .contains(cosmic_text::CacheKeyFlags::DISABLE_HINTING),
                            unhinted,
                            "{case}: {key:?}"
                        );
                        keys += 1;
                    }
                }
                assert_eq!(keys, text.len(), "{case}: a glyph a byte");
            }
        }
    }

    #[test]
    fn a_wrapping_shape_keeps_its_lines_at_its_own_width() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        // Shapes made outside every cache, at a width, for the served
        // shapes to be compared with.
        let mut fonts = library.font_system();
        let mut fresh_at = |text: &str, style: &TextStyle, scale: f32, width: f32| {
            fresh_in(&mut fonts, text, style, scale, Some(width))
        };
        for (text, size, scale) in PAST_THE_EDGE {
            let case = format!("{text:?} at {size} px x{scale}");
            let style = TextStyle::default().font_size(size);
            let unbounded = Arc::clone(engine.shape_style(text, &style, None, scale));
            let edge = unbounded.glyph_runs[0]
                .glyphs
                .iter()
                .map(|glyph| glyph.layout().x + glyph.layout().w)
                .fold(0.0_f32, f32::max);
            assert!(
                fresh_at(text, &style, scale, edge.ceil()).glyph_runs.len() > 1,
                "{case}: no longer wraps at its glyph edge's pixel ({edge}); search for a \
                 new case"
            );
            let own = unbounded.size.width as u32;
            let at_own = Arc::clone(engine.shape_style(text, &style, Some(own), scale));
            assert_eq!(at_own.glyph_runs.len(), 1, "{case}, {own} px wide");
            assert_same_layout(
                &at_own,
                &fresh_at(text, &style, scale, own as f32),
                &format!("{case}, {own} px wide: as cosmic-text lays it out there"),
            );
            // Single-line text keeps the glyph edge: the width a numeric
            // table places (`NumericFace::place`).
            let single = engine.shape_style(text, &style.max_lines(1), None, scale);
            assert_eq!(single.size.width, edge.ceil(), "{case}: single-line");
        }
        let mut checked = 0;
        for text in digit_words() {
            for size in [9.0, 11.0, 12.5, 13.0, 17.0, 24.0] {
                for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                    for style in [
                        TextStyle::default().font_size(size),
                        TextStyle::default().font_size(size).letter_spacing(0.5),
                        TextStyle::default().font_size(size).numeric(),
                    ] {
                        let unbounded = Arc::clone(engine.shape_style(&text, &style, None, scale));
                        assert!(
                            unbounded.fit.untracked_width <= unbounded.size.width,
                            "{text:?} at {size} px x{scale}: one line, no negative tracking"
                        );
                        let own = unbounded.size.width as u32;
                        let at_own =
                            Arc::clone(engine.shape_style(&text, &style, Some(own), scale));
                        assert_same_layout(
                            &at_own,
                            &fresh_at(&text, &style, scale, own as f32),
                            &format!(
                                "{text:?} at {size} px x{scale}, {own} px wide: a parent that \
                                 commits it at its own width gets its lines"
                            ),
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 240 * 6 * 5 * 3);
    }

    #[test]
    fn a_label_as_wide_as_its_limit_is_not_cut_at_a_fractional_scale() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        // At these scales some whole widths `w` give `(w / s) * s < w` in
        // f32: the widths a round trip through logical pixels would lose a
        // pixel of. The search must meet some of them.
        let mut lossy = 0;
        for size in [11.0, 13.0, 17.0] {
            let label = TextStyle::default().font_size(size).single_line();
            for text in &digit_words() {
                for scale in [1.1_f32, 1.2, 1.4, 1.75] {
                    let before = shapes(&engine);
                    let unbounded = Arc::clone(engine.shape_style(text, &label, None, scale));
                    let own = unbounded.size.width as u32;
                    if (own as f32 / scale) * scale < own as f32 {
                        lossy += 1;
                    }
                    let at_own = engine.shape_style(text, &label, Some(own), scale);
                    assert!(
                        Arc::ptr_eq(at_own, &unbounded),
                        "{text:?} at {size} px x{scale}: the label fits its own {own} px"
                    );
                    assert!(
                        shapes(&engine) <= before + 1,
                        "{text:?} at {size} px x{scale}: one shape"
                    );
                }
            }
        }
        assert!(
            lossy > 0,
            "no width the search met is one a round trip loses"
        );
    }

    #[test]
    fn a_label_wider_than_its_limit_is_cut_once() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let label = TextStyle::default().single_line();
        let text = "AAPL 187.42 and a tail";
        let natural = engine.shape_style(text, &label, None, 1.5).size.width as u32;
        let limit = natural / 2;
        let before = shapes(&engine);
        let cut = Arc::clone(engine.shape_style(text, &label, Some(limit), 1.5));
        assert!(cut.fit.truncated, "the ellipsis search cut it");
        assert!(
            cut.size.width <= limit as f32,
            "{} > {limit}",
            cut.size.width
        );
        assert!(Arc::ptr_eq(
            engine.shape_style(text, &label, Some(limit), 1.5),
            &cut
        ));
        assert_eq!(
            shapes(&engine),
            before + 1,
            "a measure and a paint, one shape"
        );
    }

    #[test]
    fn a_wrapped_shape_is_one_key_and_no_alias() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default();
        let text = "one two three four five six seven";
        let (limit, wrapped) = (60..200)
            .find_map(|limit| {
                let shaped = Arc::clone(engine.shape_style(text, &style, Some(limit), 1.0));
                (shaped.fit.wrapped && (shaped.size.width as u32) < limit)
                    .then_some((limit, shaped))
            })
            .expect("anchor: a width it wraps narrower than");
        let entries = engine.cache.table.len();
        let _ = engine.shape_style(text, &style, Some(limit), 1.0);
        assert_eq!(engine.cache.table.len(), entries, "a hit");
        let laid_out = wrapped.size.width as u32;
        assert_eq!(
            engine
                .cache
                .slot_of(TextKey::scaled_px(text, &style, Some(laid_out), 1.0)),
            None,
            "no laid-out alias"
        );
        let before = shapes(&engine);
        let _ = engine.shape_style(text, &style, Some(laid_out), 1.0);
        assert_eq!(
            shapes(&engine),
            before + 1,
            "the laid-out width is its own key"
        );
    }

    #[test]
    fn unbounded_ellipsis_text_keeps_its_line_budget() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let two = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        for (text, kept) in [
            ("one\ntwo\nthree", "one\ntwo..."),
            ("one\r\ntwo\r\nthree", "one\r\ntwo..."),
            ("one\rtwo\rthree", "one\rtwo..."),
            ("one\n\rtwo\n\rthree", "one\n\rtwo..."),
            ("one\u{2029}two\u{2029}three", "one\ntwo..."),
            ("one\ntwo\n", "one\ntwo..."),
            ("\n\n", "\n..."),
        ] {
            let shaped = Arc::clone(engine.shape_style(text, &two, None, 1.0));
            assert!(shaped.fit.truncated, "{text:?}");
            let what = format!("{text:?} keeps {kept:?}");
            assert_same_layout(&shaped, &fresh(&library, kept, &two, 1.0, None), &what);
            // A cut shape is never shared across widths: a width shapes it
            // again, to the same lines.
            let wide = engine.shape_style(text, &two, Some(400), 1.0);
            assert!(!Arc::ptr_eq(wide, &shaped), "{what}: not shared");
            assert!(wide.fit.truncated, "{what} at 400 px");
            assert_same_layout(wide, &shaped, &format!("{what} at 400 px"));
        }
        for text in ["one\ntwo", "one", ""] {
            let shaped = engine.shape_style(text, &two, None, 1.0);
            assert!(!shaped.fit.truncated, "{text:?} is within its budget");
        }
        // Wrapping text with no ellipsis is not cut.
        let plain = TextStyle::default().max_lines(2);
        assert!(
            !engine
                .shape_style("one\ntwo\nthree", &plain, None, 1.0)
                .fit
                .truncated
        );
    }

    #[test]
    fn a_style_past_the_table_answers_none_and_is_counted() {
        let library = tuffy();
        let mut wide = TextEngine::new(&library);
        let _ = wide.style(&TextStyle::default());
        let past = wide.style(&TextStyle::default().bold());
        let mut engine = TextEngine::new(&library);
        let _ = engine.style(&TextStyle::default());
        assert!(engine.shape("AAPL", past, Some(40), 1.0).is_none());
        assert!(engine.text_style(past).is_none());
        assert!(engine.family_status(past).is_none());
        assert!(engine.numeric(past).is_none());
        assert!(engine.line_box(past, 1.0).is_none());
        assert_eq!(engine.unknown_styles(), 5);
        assert_eq!(shapes(&engine), 0, "nothing is shaped for it");
    }

    #[test]
    fn a_line_box_is_a_one_line_shape_of_the_style() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        for style in [
            TextStyle::default(),
            TextStyle::default().font_size(24.0).line_height(1.0),
            TextStyle::default().font_size(11.0).single_line(),
        ] {
            let id = engine.style(&style);
            for scale in [1.0, 1.5, 1.75, 2.0] {
                let line = engine.line_box(id, scale).expect("registered");
                let shaped = engine.shape_style("AAPL 187.42", &style, None, scale);
                assert_eq!(line.height, shaped.size.height, "{style:?} x{scale}");
                assert_eq!(
                    Some(line.baseline),
                    shaped.first_baseline,
                    "{style:?} x{scale}: the row a non-empty label draws on"
                );
                let before = shapes(&engine);
                assert_eq!(engine.line_box(id, scale), Some(line));
                assert_eq!(shapes(&engine), before, "kept: no shape the second time");
            }
        }
        // Kept for the last scale asked: going back to another shapes once.
        let id = engine.style(&TextStyle::default());
        let before = shapes(&engine);
        let again = engine.line_box(id, 1.0);
        assert_eq!(shapes(&engine), before + 1, "replaced by the last scale");
        assert_eq!(engine.line_box(id, 1.0), again);
        assert_eq!(shapes(&engine), before + 1, "kept again");
    }

    #[test]
    fn a_numeric_style_that_can_wrap_gets_no_table() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        let single = TextStyle::default().font_size(13.0).numeric().max_lines(1);
        engine.prewarm(&[crate::FontSpec::of(&single)]);
        let wraps = engine.style(&single.max_lines(0));
        let id = engine.style(&single);
        assert_eq!(engine.wrapping_numeric_styles(), 1);
        let started = std::time::Instant::now();
        while engine.numeric(id).is_none() {
            engine.drain_numeric();
            assert!(started.elapsed().as_secs() < 120, "no numeric table landed");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            engine.numeric(wraps).is_none(),
            "a style that can wrap is shaped"
        );
        let _ = engine.style(&single.max_lines(3));
        let _ = engine.style(&single.max_lines(0));
        assert_eq!(
            engine.wrapping_numeric_styles(),
            2,
            "an equal style is not counted again"
        );
    }

    #[test]
    fn widths_past_the_exact_range_are_unbounded() {
        let style = TextStyle::default();
        let label = TextStyle::default().single_line();
        let key = |style: &TextStyle, px| TextKey::scaled_px("x", style, px, 1.0).width();
        assert_eq!(key(&style, Some(80)), WidthKey::Px(80));
        assert_eq!(
            key(&label, Some(80)),
            WidthKey::Px(80),
            "ellipsis keys on its width"
        );
        let clip = TextStyle::default().max_lines(1);
        assert_eq!(
            key(&clip, Some(80)),
            WidthKey::Unbounded,
            "single-line clip text"
        );
        let max = crate::text_key::MAX_EXACT_PX;
        assert_eq!(key(&style, Some(max)), WidthKey::Px(max));
        assert_eq!(key(&style, Some(max + 1)), WidthKey::Unbounded);
        assert_eq!(key(&style, None), WidthKey::Unbounded);
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let text = "AAPL 187.42";
        for style in [style, label] {
            let unbounded = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            let before = shapes(&engine);
            let past = engine.shape_style(text, &style, Some(max + 1), 1.0);
            assert!(Arc::ptr_eq(past, &unbounded), "{style:?}: no width");
            assert_eq!(shapes(&engine), before, "{style:?}: no shape");
            let zero = engine.shape_style(text, &style, Some(0), 1.0);
            assert!(
                !Arc::ptr_eq(zero, &unbounded),
                "{style:?}: nothing fits 0 px"
            );
            assert_same_layout(zero, &fresh(&library, text, &style, 1.0, Some(0.0)), "0 px");
        }
    }

    /// F-321's scene: a terminal's four faces (here Tuffy, Tuffy with
    /// numeric shaping, Plex and Plex italic), each drawing letters and
    /// figures, need eight shape plans.
    fn four_faces() -> (FontLibrary, [FontSpec; 4]) {
        use crate::style::{FontStyle, FontWeight};
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build();
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let tuffy = FontSpec::new(None, FontWeight::Normal);
        let specs = [
            tuffy,
            FontSpec {
                shaping: TextShaping::Numeric,
                ..tuffy
            },
            FontSpec::new(plex, FontWeight::Normal),
            FontSpec {
                style: FontStyle::Italic,
                ..FontSpec::new(plex, FontWeight::Normal)
            },
        ];
        (library, specs)
    }

    /// One frame of a scene: a new line in each style, so each shape misses
    /// the shape cache. Returns the plans the frame built.
    fn scene_frame(engine: &mut TextEngine, specs: &[FontSpec], frame: usize) -> u64 {
        let before = engine.shape_plans_built();
        for (index, spec) in specs.iter().enumerate() {
            let line = format!("AAPL {}.{index:02} +1.{}%", 180 + frame, frame % 10);
            let _ = engine.shape_style(&line, &spec.text_style(), None, 2.0);
        }
        engine.shape_plans_built() - before
    }

    /// After its prewarm, an engine builds no shape plan inside a frame of
    /// four faces. A font system keeping cosmic-text's 6 plans rebuilds
    /// them every frame: the eight plans cycle through six slots first in,
    /// first out, so each is gone by its next use. A cache shrunk to 6 drops
    /// its earliest plans.
    #[test]
    fn a_four_face_frame_builds_no_shape_plan() {
        let (library, specs) = four_faces();
        let mut engine = TextEngine::new(&library);
        let report = engine.prewarm(&specs);
        assert_eq!(report.shape_plans(), 8, "four faces, letters and figures");
        let built: Vec<u64> = (0..4)
            .map(|frame| scene_frame(&mut engine, &specs, frame))
            .collect();
        assert_eq!(built, [0; 4], "an engine keeps all eight plans");
        assert_eq!(shapes(&engine), 4 + 16, "every line missed the cache");
        // Shrunk to 6, the cache drops its two earliest plans (the first
        // style's), so the next frame rebuilds those and then the rotation
        // rebuilds the rest: 8. Dropping the two latest would rebuild 2.
        engine.fonts.set_shape_plan_limit(6);
        assert_eq!(
            scene_frame(&mut engine, &specs, 4),
            8,
            "shrunk from the front"
        );

        let mut six = TextEngine::new(&library);
        six.fonts.set_shape_plan_limit(6);
        let _ = six.prewarm(&specs);
        let built: Vec<u64> = (0..4)
            .map(|frame| scene_frame(&mut six, &specs, frame))
            .collect();
        assert_eq!(built, [8; 4], "six plans: each frame rebuilds all eight");
    }

    /// An engine keeps exactly its limit of plans; a font system nobody
    /// sized keeps cosmic-text's 6; and a limit of 0 keeps the latest plan.
    #[test]
    fn the_plan_limit_is_kept_exactly() {
        const LIMIT: usize = crate::SHAPE_PLAN_CACHE_LIMIT;
        let (library, specs) = four_faces();
        // Full, with the scene's 8 plans first: a frame builds none. Two
        // plans more drop the two earliest (the first style's), and the
        // rotation then rebuilds all 8.
        let mut engine = TextEngine::new(&library);
        let _ = engine.prewarm(&specs);
        fill_plans(&mut engine, 0, LIMIT - 8);
        assert_eq!(scene_frame(&mut engine, &specs, 0), 0, "64 plans kept");
        fill_plans(&mut engine, LIMIT, 2);
        assert_eq!(
            scene_frame(&mut engine, &specs, 1),
            8,
            "two more drop the earliest"
        );

        // Unsized (`None`): the 6 plans of three styles fit, the 8 of four
        // do not.
        let mut unsized_engine = TextEngine::new(&library);
        unsized_engine.fonts =
            CosmicFontSystem::new_with_locale_and_db("en-US".into(), library.db.clone());
        let _ = unsized_engine.prewarm(&specs[..3]);
        assert_eq!(
            scene_frame(&mut unsized_engine, &specs[..3], 0),
            0,
            "six plans fit"
        );
        let _ = unsized_engine.prewarm(&specs);
        assert_eq!(
            scene_frame(&mut unsized_engine, &specs, 1),
            8,
            "eight do not"
        );

        // A limit of 0 is 1: the latest plan stays, the earlier goes. A line
        // of figures takes one plan, as cosmic-text's ellipsis (shaped
        // with every line) has no script either.
        let mut one = TextEngine::new(&library);
        assert_eq!(shape_raw(&mut one, "Tuffy", None, "187.42"), 1);
        assert_eq!(shape_raw(&mut one, "IBM Plex Sans", None, "187.42"), 1);
        one.fonts.set_shape_plan_limit(0);
        assert_eq!(
            shape_raw(&mut one, "IBM Plex Sans", None, "187.42"),
            0,
            "the latest plan kept"
        );
        assert_eq!(
            shape_raw(&mut one, "Tuffy", None, "187.42"),
            1,
            "the earlier dropped"
        );
    }

    /// Scenes in host fonts: the default family (a variable `.SF NS` on the
    /// owner's Mac, whose weights shared their plans when measured) and
    /// Menlo, each at normal and bold, which fit cosmic-text's 6 plans;
    /// then the same with the default family's tabular figures (numeric
    /// shaping) added, which need 8.
    #[cfg(target_os = "macos")]
    fn host_scenes() -> [(&'static str, FontLibrary, Vec<FontSpec>); 2] {
        use crate::style::FontWeight;
        let menlo = Some(FontFamily::intern("Menlo"));
        let four = vec![
            FontSpec::new(None, FontWeight::Normal),
            FontSpec::new(None, FontWeight::Bold),
            FontSpec::new(menlo, FontWeight::Normal),
            FontSpec::new(menlo, FontWeight::Bold),
        ];
        let mut five = four.clone();
        five.push(FontSpec {
            shaping: TextShaping::Numeric,
            ..FontSpec::new(None, FontWeight::Normal)
        });
        [
            ("host, 4 styles", FontLibrary::builder().build(), four),
            ("host, 5 styles", FontLibrary::builder().build(), five),
        ]
    }

    /// The scenes' text cost per frame, in alternating rounds: the fewest
    /// instructions the frame loop's thread retired (macOS) and the fastest
    /// wall time of any round. Each scene runs with cosmic-text's 6 plans
    /// and with an engine's limit; the bundled one also with the cache full,
    /// its own plans behind 56 others, so each lookup scans them first.
    /// Timing, so ignored: run it in release with `--ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn scene_frame_costs() {
        const LIMIT: usize = crate::SHAPE_PLAN_CACHE_LIMIT;
        let (library, specs) = four_faces();
        scene_frame_costs_of(
            "bundled, 4 styles",
            &library,
            &specs,
            &[(6, 0), (LIMIT, 0), (LIMIT, LIMIT - 8)],
        );
        #[cfg(target_os = "macos")]
        for (name, library, specs) in host_scenes() {
            scene_frame_costs_of(name, &library, &specs, &[(6, 0), (LIMIT, 0)]);
        }
    }

    /// The instructions the calling thread retires running `work` (macOS;
    /// 0 elsewhere). The readings' process-wide calls fall outside it.
    fn thread_instructions_over(work: impl FnOnce()) -> u64 {
        #[cfg(target_os = "macos")]
        {
            use kui_counters::cpu::CpuReading;
            let start = CpuReading::start();
            work();
            CpuReading::end().since(start).thread_instructions
        }
        #[cfg(not(target_os = "macos"))]
        {
            work();
            0
        }
    }

    /// Shape `text` in `family` with `features` on `engine`'s font system
    /// directly, past the engine's cache. Returns the plans it built.
    fn shape_raw(
        engine: &mut TextEngine,
        family: &str,
        features: Option<cosmic_text::FontFeatures>,
        text: &str,
    ) -> u64 {
        use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping};
        let before = engine.shape_plans_built();
        let mut attrs = Attrs::new().family(Family::Name(family));
        if let Some(features) = features {
            attrs = attrs.font_features(features);
        }
        let mut buffer = Buffer::new_empty(Metrics::new(26.0, 32.0));
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut engine.fonts, false);
        engine.shape_plans_built() - before
    }

    /// Build `count` (even) shape plans no scene uses in `engine`: a line of
    /// letters and figures in Tuffy and Plex by turns, each with its own
    /// feature tag (numbered from `first`), so each line takes two plans of
    /// its own. They share faces with the scenes' styles, so a lookup past
    /// them compares keys.
    fn fill_plans(engine: &mut TextEngine, first: usize, count: usize) {
        use cosmic_text::{Feature, FeatureTag, FontFeatures};
        for index in first..first + count / 2 {
            let tag = format!("s{index:03}");
            let tag: [u8; 4] = tag.as_bytes().try_into().expect("a four-letter tag");
            let features = FontFeatures {
                features: vec![Feature {
                    tag: FeatureTag::new(&tag),
                    value: 1,
                }],
            };
            let family = if index % 2 == 0 {
                "Tuffy"
            } else {
                "IBM Plex Sans"
            };
            assert_eq!(
                shape_raw(engine, family, Some(features), "AAPL 187.42"),
                2,
                "two plans a line"
            );
        }
    }

    /// `scene_frame_costs` for one scene: each arm is a plan limit and how
    /// many plans no scene uses are built before the prewarm.
    fn scene_frame_costs_of(
        name: &str,
        library: &FontLibrary,
        specs: &[FontSpec],
        arms: &[(usize, usize)],
    ) {
        use std::time::{Duration, Instant};
        const FRAMES: usize = 2_000;
        const ROUNDS: usize = 7;
        let mut fastest = vec![Duration::MAX; arms.len()];
        let mut fewest = vec![u64::MAX; arms.len()];
        let mut built = vec![0; arms.len()];
        let mut planned = vec![0; arms.len()];
        for _ in 0..ROUNDS {
            for (index, &(limit, fill)) in arms.iter().enumerate() {
                let mut engine = TextEngine::new(library);
                engine.fonts.set_shape_plan_limit(limit);
                fill_plans(&mut engine, 0, fill);
                let _ = engine.prewarm(specs);
                planned[index] = engine.shape_plans_built() - fill as u64;
                let before = engine.shape_plans_built();
                let started = Instant::now();
                let instructions = thread_instructions_over(|| {
                    for frame in 0..FRAMES {
                        let _ = scene_frame(&mut engine, specs, frame);
                    }
                });
                let elapsed = started.elapsed();
                fewest[index] = fewest[index].min(instructions / FRAMES as u64);
                fastest[index] = fastest[index].min(elapsed / FRAMES as u32);
                built[index] = engine.shape_plans_built() - before;
            }
        }
        for (index, &(limit, fill)) in arms.iter().enumerate() {
            println!(
                "{name} ({} plans), limit {limit:>2}, {fill:>2} other plans ahead: {:.1} plans \
                 built, {} instructions, {:?} per frame",
                planned[index],
                built[index] as f64 / FRAMES as f64,
                fewest[index],
                fastest[index],
            );
        }
    }
}
