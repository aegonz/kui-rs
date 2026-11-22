//! One canonical text key and one shaped-text cache for layout, damage
//! and render (PERF-23, G11).
//!
//! Layout, damage and render look text up in this one cache. Layout and
//! damage key at scale 1, render at the primitive's effective scale (the
//! display's scale times its transform's), so a changed string is shaped
//! once a frame at scale 1, not once per pass (MR-10), and once more at any
//! other scale. A 1 px resize reshapes no label that fits.
//!
//! [`TextKey`] holds every input that changes a shape: the content's hash,
//! the exact font size at the shaping scale, every [`ShapeAttrs`] field
//! (the family as its interned id, letter spacing at the shaping scale)
//! and a [`WidthKey`].
//! [`ShapedTextCache`] keeps the content beside each `Arc<ShapedText>`
//! and compares it on every hit.
//!
//! Width canonicalization: a shape that does not depend on the width is
//! stored once, under [`WidthKey::Unbounded`]. A bounded request takes
//! that entry only when it is exactly the shape the request's width would
//! produce ([`ShapedText::fits`]), and a miss whose shape equals the
//! unbounded shape is stored there ([`ShapedText::equals_unbounded_shape`]).
//! So a 1 px resize reshapes no label that fits, while wrapping,
//! right-to-left and truncated text keep one entry per width lane.
//!
//! Laid-out alias: layout keys on its constraint, render and damage on the
//! laid-out width. A wrapped or truncated shape that is also the shape at
//! its laid-out width ([`ShapedText::laid_out_alias`]) is stored under
//! that lane too, sharing the `Arc`s, so render and damage hit it.

use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lru::LruCache;
use rustc_hash::FxHasher;

use crate::family::FontFamily;
use crate::style::{FontStyle, ShapeAttrs, TextOverflow, TextStyle};

use super::counters::lock_text_system;
use super::{ShapedText, TextSystem};

/// Default capacity in entries, until the cache is bounded by bytes.
const DEFAULT_CAPACITY: usize = 10_000;

/// Whether this style truncates its content from the exact max width
/// (ellipsis rewrite). Mirrors the `TextBuffer::new` ellipsization arms:
/// `Ellipsis` with a line cap of 1 (single-line) or more (multi-line);
/// `max_lines == 0` never truncates.
pub(crate) fn ellipsis_truncates(style: &TextStyle) -> bool {
    style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines > 0
}

/// The width cosmic-text wraps at for a caller's `max_width` (F2): whole
/// pixels for wrapping text, so every occupant of a [`WidthKey::Bin`] saw
/// the same wrap input; exact for ellipsis text; `None` for unbounded
/// (never `Some(f32::MAX)`, F4).
pub(crate) fn shaping_max_width(style: &TextStyle, max_width: Option<f32>) -> Option<f32> {
    match max_width {
        Some(width) if width.is_finite() => {
            if ellipsis_truncates(style) {
                Some(width)
            } else {
                Some(width.round())
            }
        }
        _ => None,
    }
}

/// The width lane of a [`TextKey`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WidthKey {
    /// Shaped without a width: unbounded requests, single-line text that
    /// does not truncate, and every width a fitting label serves.
    Unbounded,
    /// Wrapping text shaped at this whole-pixel width.
    Bin(i32),
    /// Ellipsis text truncated at this exact width (`f32` bits).
    Exact(u32),
    /// Wrapping or ellipsis text shaped at this width in whole device
    /// pixels: the owned engine's one bounded lane
    /// ([`TextKey::scaled_px`]). A whole width needs no rounding and no
    /// float bits, so a measure and a paint that hand the engine the same
    /// pixels share one key.
    Px(u32),
}

/// The widest width, in device pixels, the [`WidthKey::Px`] lane keeps:
/// past it `px as f32` is no longer exact, and a request is unbounded.
pub const MAX_EXACT_PX: u32 = 1 << 24;

impl WidthKey {
    /// The lane of a request at `max_width` (already at the shaping scale).
    pub(crate) fn for_request(style: &TextStyle, max_width: Option<f32>) -> Self {
        match max_width {
            Some(width) if width.is_finite() => {
                if ellipsis_truncates(style) {
                    Self::Exact(width.to_bits())
                } else if style.shape.max_lines == 1 {
                    // `TextBuffer::new` shapes single-line text unbounded.
                    Self::Unbounded
                } else {
                    Self::Bin(width.round() as i32)
                }
            }
            _ => Self::Unbounded,
        }
    }

    /// The lane of an engine request at `max_width_px` whole device
    /// pixels: [`Self::for_request`]'s rule with one bounded lane. Ellipsis
    /// text keys on its width, other single-line text is unbounded, and
    /// everything else wraps at its width. A width past [`MAX_EXACT_PX`] is
    /// unbounded.
    pub(crate) fn for_px(style: &TextStyle, max_width_px: Option<u32>) -> Self {
        match max_width_px {
            Some(px) if px <= MAX_EXACT_PX => {
                if ellipsis_truncates(style) || style.shape.max_lines != 1 {
                    Self::Px(px)
                } else {
                    // `TextBuffer::new` shapes single-line text unbounded.
                    Self::Unbounded
                }
            }
            _ => Self::Unbounded,
        }
    }

    /// The width cosmic-text gets for this lane.
    pub(crate) const fn shaping_width(self) -> Option<f32> {
        match self {
            Self::Unbounded => None,
            Self::Bin(px) => Some(px as f32),
            Self::Exact(bits) => Some(f32::from_bits(bits)),
            Self::Px(px) => Some(px as f32),
        }
    }
}

/// The one cache key for shaped text. Colour, decoration and alignment are
/// not in it: they do not change a shape.
///
/// The key is hashed once, when it is made: the content's hash and every
/// field but the width go into `base_hash`, and hashing the key writes one
/// word, that hash mixed with the width lane. So a lookup, and a second
/// lookup in another lane, hash no field again; the owned engine's cache
/// passes the word through as the hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextKey {
    /// The content's hash, then every field below but `width` packed into
    /// four words, hashed when the key was made. It stands in for the
    /// content's hash in equality: with the other fields equal, it is a
    /// one-to-one function of that hash on a 64-bit target (the content's
    /// hash is the first word, each FxHasher step adds a word and
    /// multiplies by an odd constant, and its finish rotates), so two keys
    /// are equal exactly when their content hashes and fields are.
    base_hash: u64,
    content_len: u32,
    font_size_bits: u32,
    shape: ShapeAttrsKey,
    width: WidthKey,
}

impl Hash for TextKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.lane_hash());
    }
}

/// murmur3's 64-bit finalizer: every input bit reaches every output bit,
/// so a pass-through hasher's table sees well-spread hashes.
#[inline]
const fn mix64(mut hash: u64) -> u64 {
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^ (hash >> 33)
}

/// The hasher of the owned engine's shape cache: a [`TextKey`] writes its
/// one finished word, which this returns as the hash. Other writes, which
/// no key makes, are folded in so the hasher stays a hasher.
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn write_u64(&mut self, word: u64) {
        self.0 = word;
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = mix64(self.0 ^ u64::from(*byte));
        }
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Builds [`KeyHasher`]s.
pub(crate) type KeyHashBuilder = std::hash::BuildHasherDefault<KeyHasher>;

/// [`ShapeAttrs`] as key fields, letter spacing at the shaping scale. The
/// family is its id, 0 for none, so it packs into 32 bits of a hashed word
/// ([`Self::words`]) rather than an `Option` discriminant and the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShapeAttrsKey {
    family: u32,
    letter_spacing_bits: u32,
    line_height_bits: u32,
    max_lines: u32,
    weight: u16,
    italic: bool,
    shaping: u8,
    overflow: u8,
}

impl ShapeAttrsKey {
    /// The fields packed into three words, no two fields sharing a bit:
    /// three hasher steps where one per field took eight. Destructured
    /// without `..`, so a field added and not packed does not compile.
    fn words(self) -> [u64; 3] {
        let Self {
            family,
            letter_spacing_bits,
            line_height_bits,
            max_lines,
            weight,
            italic,
            shaping,
            overflow,
        } = self;
        [
            u64::from(family) | (u64::from(letter_spacing_bits) << 32),
            u64::from(line_height_bits) | (u64::from(max_lines) << 32),
            u64::from(weight)
                | (u64::from(italic) << 16)
                | (u64::from(shaping) << 24)
                | (u64::from(overflow) << 32),
        ]
    }
}

impl TextKey {
    /// The key for `content` in `style` at `max_width`, in logical pixels.
    #[must_use]
    pub fn new(content: &str, style: &TextStyle, max_width: Option<f32>) -> Self {
        Self::scaled(content, style, max_width, 1.0)
    }

    /// The key for shaping at `scale`: font size, letter spacing and width
    /// are multiplied by it, as the shaped style is. Equal to
    /// [`Self::new`] at `scale == 1.0`.
    ///
    /// Both structs are destructured without `..`: a style field added and
    /// not named here does not compile, so no shaping input can be left out
    /// of the key by accident. The family is an interned id, so the content
    /// is the only string hashed.
    #[must_use]
    pub fn scaled(content: &str, style: &TextStyle, max_width: Option<f32>, scale: f32) -> Self {
        Self::unbounded(content, style, scale).with_width(WidthKey::for_request(
            style,
            max_width.map(|width| width * scale),
        ))
    }

    /// The owned engine's key for shaping at `scale` at `max_width_px`
    /// whole device pixels ([`WidthKey::Px`]): [`Self::scaled`]'s fields,
    /// with the width taken as it is.
    #[must_use]
    pub fn scaled_px(
        content: &str,
        style: &TextStyle,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Self {
        Self::unbounded(content, style, scale).with_width(WidthKey::for_px(style, max_width_px))
    }

    /// The key's fields for shaping at `scale`, in the unbounded lane.
    fn unbounded(content: &str, style: &TextStyle, scale: f32) -> Self {
        let TextStyle {
            shape,
            font_size,
            color: _,
            decoration: _,
            align: _,
        } = *style;
        let ShapeAttrs {
            family,
            weight,
            style: font_style,
            shaping,
            overflow,
            max_lines,
            line_height,
            letter_spacing,
        } = shape;
        let mut content_hasher = FxHasher::default();
        content.hash(&mut content_hasher);
        let content_hash = content_hasher.finish();
        let content_len = u32::try_from(content.len()).unwrap_or(u32::MAX);
        let font_size_bits = (font_size * scale).to_bits();
        let shape = ShapeAttrsKey {
            family: family.map_or(0, FontFamily::id),
            letter_spacing_bits: (letter_spacing * scale).to_bits(),
            line_height_bits: line_height.to_bits(),
            max_lines,
            weight: weight.to_numeric(),
            italic: font_style == FontStyle::Italic,
            shaping: shaping as u8,
            overflow: overflow as u8,
        };
        let mut base_hasher = FxHasher::default();
        base_hasher.write_u64(content_hash);
        base_hasher.write_u64(u64::from(content_len) | (u64::from(font_size_bits) << 32));
        for word in shape.words() {
            base_hasher.write_u64(word);
        }
        Self {
            base_hash: base_hasher.finish(),
            content_len,
            font_size_bits,
            shape,
            width: WidthKey::Unbounded,
        }
    }

    /// The word this key hashes as: the fields' hash, made once, mixed
    /// with the width lane.
    #[inline]
    const fn lane_hash(&self) -> u64 {
        let lane = match self.width {
            WidthKey::Unbounded => 0,
            WidthKey::Bin(px) => (1 << 32) | px as u32 as u64,
            WidthKey::Exact(bits) => (2 << 32) | bits as u64,
            WidthKey::Px(px) => (3 << 32) | px as u64,
        };
        mix64(self.base_hash ^ mix64(lane))
    }

    /// This key's width lane.
    #[must_use]
    pub const fn width(&self) -> WidthKey {
        self.width
    }

    /// This key in another width lane.
    #[must_use]
    pub const fn with_width(mut self, width: WidthKey) -> Self {
        self.width = width;
        self
    }
}

struct Entry {
    /// The shaped string. The key holds only its hash, so every hit
    /// compares it. An `Arc` so a laid-out alias shares it.
    content: Arc<str>,
    shaped: Arc<ShapedText>,
}

/// The shaped-text cache one `TextSystem` owns and every measurer and
/// renderer over it shares: layout, damage, atlas preparation and
/// tessellation all look up here under a [`TextKey`].
pub struct ShapedTextCache {
    map: parking_lot::Mutex<LruCache<TextKey, Entry>>,
    /// Moves on every font load; an insert carrying an older one is
    /// dropped (it was shaped against the old font db).
    generation: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ShapedTextCache {
    /// A cache holding up to 10,000 entries.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    /// A cache holding up to `capacity` entries.
    ///
    /// # Panics
    ///
    /// Panics when `capacity` is zero.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            map: parking_lot::Mutex::new(LruCache::new(
                NonZeroUsize::new(capacity).expect("capacity must be > 0"),
            )),
            generation: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// The cached shape for `key`. A bounded request first takes the
    /// `Unbounded` entry when that entry is exactly its shape
    /// ([`ShapedText::fits`]). Counts one hit or one miss.
    pub(crate) fn get(
        &self,
        key: TextKey,
        content: &str,
        style: &TextStyle,
    ) -> Option<Arc<ShapedText>> {
        let found = {
            let mut map = self.map.lock();
            let width = key.width();
            let shared = if width == WidthKey::Unbounded {
                None
            } else {
                map.get(&key.with_width(WidthKey::Unbounded))
                    .filter(|entry| {
                        &*entry.content == content
                            && entry.shaped.fits(style, width.shaping_width())
                    })
                    .map(|entry| Arc::clone(&entry.shaped))
            };
            shared.or_else(|| {
                map.get(&key)
                    .filter(|entry| &*entry.content == content)
                    .map(|entry| Arc::clone(&entry.shaped))
            })
        };
        if found.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "metrics")]
            crate::counters::FRAME_TEXT_COUNTERS.inc_text_cache_hit();
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "metrics")]
            crate::counters::FRAME_TEXT_COUNTERS.inc_text_cache_miss();
        }
        found
    }

    /// Store `shaped`, made for `key`'s request in `style` (the shaping
    /// style) against the font db of `generation`. A shape equal to the
    /// unbounded shape goes under `Unbounded`; any other bounded shape goes
    /// under `key` and, when it is also the shape at its laid-out width,
    /// under that lane too ([`ShapedText::laid_out_alias`]). Dropped when
    /// the generation moved since.
    pub(crate) fn insert(
        &self,
        key: TextKey,
        content: &str,
        style: &TextStyle,
        shaped: Arc<ShapedText>,
        generation: u64,
    ) {
        let (target, alias) = match key.width().shaping_width() {
            Some(width) if shaped.equals_unbounded_shape(style, Some(width)) => {
                (key.with_width(WidthKey::Unbounded), None)
            }
            Some(width) => {
                let alias = shaped
                    .laid_out_alias(style, width)
                    .map(|laid_out| key.with_width(WidthKey::for_request(style, Some(laid_out))))
                    .filter(|alias| *alias != key);
                (key, alias)
            }
            None => (key, None),
        };
        // Allocate before taking the map lock.
        let content: Arc<str> = Arc::from(content);
        let mut map = self.map.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        if let Some(alias) = alias {
            map.put(
                alias,
                Entry {
                    content: Arc::clone(&content),
                    shaped: Arc::clone(&shaped),
                },
            );
        }
        map.put(target, Entry { content, shaped });
    }

    /// Drop every entry and move to a new generation. `TextSystem` calls
    /// it on a font load, under the text lock.
    pub(crate) fn invalidate(&self) {
        let mut map = self.map.lock();
        self.generation.fetch_add(1, Ordering::AcqRel);
        map.clear();
    }

    /// The current generation: the font-db version.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Lookups that found a shape.
    #[must_use]
    pub fn hit_count(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// Lookups that found none.
    #[must_use]
    pub fn miss_count(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }

    /// Zero both counts.
    pub fn clear_stats(&self) {
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
    }

    /// Entries held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.lock().len()
    }

    /// Whether no entry is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.lock().is_empty()
    }
}

impl Default for ShapedTextCache {
    fn default() -> Self {
        Self::new()
    }
}

/// The shaped text for `content` in `style` at `max_width`, shaped at
/// `scale`: the one get-or-shape path of layout, damage, atlas preparation
/// and tessellation. A hit takes no text lock and copies no style (only
/// the cache's short map lock, never held while shaping). A miss
/// builds the scaled style, shapes once under the text lock (reading the
/// cache generation there, so a font load cannot slip between), and
/// stores the result.
///
/// `cache` must be `system`'s own cache (or a fresh one), which is why
/// this stays crate-private: outside the crate the path is reached
/// through a [`TextMeasurer`](crate::TextMeasurer), which holds the pair.
pub(crate) fn shape_cached(
    system: &Mutex<TextSystem>,
    cache: &ShapedTextCache,
    content: &str,
    style: &TextStyle,
    max_width: Option<f32>,
    scale: f32,
) -> Arc<ShapedText> {
    // The oracle's fresh frame neither reads nor fills the cache (A5).
    #[cfg(feature = "incremental-oracle")]
    if crate::oracle::bypass_caches() {
        return Arc::new(oracle_shape_uncached(
            system, content, style, max_width, scale,
        ));
    }
    let key = TextKey::scaled(content, style, max_width, scale);
    if let Some(shaped) = cache.get(key, content, style) {
        #[cfg(feature = "incremental-oracle")]
        if crate::oracle::recompute_on_hit() {
            oracle_recompute_hit(system, content, style, max_width, scale, &shaped);
        }
        return shaped;
    }
    let (style, max_width) = if scale.to_bits() == 1.0_f32.to_bits() {
        (*style, max_width)
    } else {
        let mut scaled = *style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        (scaled, max_width.map(|width| width * scale))
    };
    let (buffer, generation) = {
        let mut system = lock_text_system(system);
        let generation = cache.generation();
        (system.create_buffer(content, &style, max_width), generation)
    };
    let shaped = Arc::new(ShapedText::from_buffer(&buffer));
    cache.insert(key, content, &style, Arc::clone(&shaped), generation);
    shaped
}

/// What [`shape_cached`]'s miss path shapes for this request, with no cache
/// read or written (A5): the scaled style, then one shape under the text
/// lock.
#[cfg(feature = "incremental-oracle")]
fn oracle_shape_uncached(
    system: &Mutex<TextSystem>,
    content: &str,
    style: &TextStyle,
    max_width: Option<f32>,
    scale: f32,
) -> ShapedText {
    let mut scaled = *style;
    scaled.font_size *= scale;
    scaled.shape.letter_spacing *= scale;
    let max_width = max_width.map(|width| width * scale);
    ShapedText::from_buffer(&lock_text_system(system).create_buffer(content, &scaled, max_width))
}

/// Debug recompute of a shaped-text cache hit (A5): shape the request again
/// uncached and panic unless its metrics equal the hit's exactly. Shaping
/// one string twice against one font system is deterministic, so a
/// difference means the key, or a canonicalization that served another
/// width lane's entry, missed an input the shape reads.
#[cfg(feature = "incremental-oracle")]
#[cold]
fn oracle_recompute_hit(
    system: &Mutex<TextSystem>,
    content: &str,
    style: &TextStyle,
    max_width: Option<f32>,
    scale: f32,
    cached: &ShapedText,
) {
    let recomputed = oracle_shape_uncached(system, content, style, max_width, scale).metrics();
    crate::oracle::count_checked_shape();
    assert_eq!(
        recomputed,
        cached.metrics(),
        "incremental-oracle: stale shape-cache hit for {content:?} at max_width {max_width:?}, \
         scale {scale}, under {style:?}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui_types::{Align2, Color};

    use crate::TextCounters;
    use crate::buffer_cache::PhysicalPositionedGlyph;
    use crate::style::{FontWeight, TextShaping};

    const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";

    fn system() -> Mutex<TextSystem> {
        Mutex::new(TextSystem::new())
    }

    fn shapes(work: impl FnOnce()) -> u64 {
        let before = TextCounters::this_thread();
        work();
        TextCounters::this_thread().since(before).shape_invocations
    }

    /// A fresh shape, bypassing every cache.
    fn fresh(
        system: &Mutex<TextSystem>,
        text: &str,
        style: &TextStyle,
        width: Option<f32>,
    ) -> ShapedText {
        ShapedText::from_buffer(&lock_text_system(system).create_buffer(text, style, width))
    }

    fn physical_glyphs(shaped: &ShapedText) -> Vec<PhysicalPositionedGlyph> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| {
                run.glyphs
                    .iter()
                    .map(move |glyph| glyph.physical((0.0, run.line_y)))
            })
            .collect()
    }

    fn assert_same_layout(served: &ShapedText, fresh: &ShapedText, what: &str) {
        assert_eq!(served.size, fresh.size, "{what}: size");
        assert_eq!(
            served.first_baseline, fresh.first_baseline,
            "{what}: first baseline"
        );
        assert_eq!(
            served.last_baseline, fresh.last_baseline,
            "{what}: last baseline"
        );
        assert_eq!(
            physical_glyphs(served),
            physical_glyphs(fresh),
            "{what}: glyphs"
        );
    }

    // ---- keys ----

    /// A hasher that records what it is fed.
    #[derive(Default)]
    struct Recording {
        words: Vec<u64>,
        other_bytes: usize,
    }

    impl Hasher for Recording {
        fn write(&mut self, bytes: &[u8]) {
            self.other_bytes += bytes.len();
        }

        fn write_u64(&mut self, word: u64) {
            self.words.push(word);
        }

        fn finish(&self) -> u64 {
            0
        }
    }

    fn word(key: TextKey) -> u64 {
        let mut recording = Recording::default();
        key.hash(&mut recording);
        assert_eq!(
            (recording.words.len(), recording.other_bytes),
            (1, 0),
            "a key hashes as one word, its fields hashed when it was made"
        );
        recording.words[0]
    }

    #[test]
    fn a_key_hashes_as_one_word_made_once() {
        let style = TextStyle::default();
        let bounded = TextKey::new("AAPL 187.42", &style, Some(120.0));
        assert_eq!(bounded.width(), WidthKey::Bin(120));
        assert_eq!(
            word(bounded),
            word(TextKey::new("AAPL 187.42", &style, Some(120.0)))
        );
        // Another lane is another word, and the same word as a key made in
        // that lane: equal keys hash alike.
        let unbounded = bounded.with_width(WidthKey::Unbounded);
        assert_eq!(unbounded, TextKey::new("AAPL 187.42", &style, None));
        assert_eq!(
            word(unbounded),
            word(TextKey::new("AAPL 187.42", &style, None))
        );
        assert_ne!(word(unbounded), word(bounded));
        assert_ne!(
            word(TextKey::new("AAPL 187.42", &style.bold(), None)),
            word(unbounded)
        );
        // Spread well enough for a table that takes the word as the hash:
        // no two of 20,000 prices share a word, and hashbrown's 7-bit tag
        // (the top bits) takes every value.
        let words: Vec<u64> = (0..20_000)
            .map(|index| word(TextKey::new(&format!("{index}.25"), &style, None)))
            .collect();
        let mut distinct = words.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), words.len());
        let mut tags: Vec<u64> = words.iter().map(|word| word >> 57).collect();
        tags.sort_unstable();
        tags.dedup();
        assert_eq!(tags.len(), 128);
    }

    #[test]
    fn scale_one_keys_equal_logical_keys() {
        let style = TextStyle::default().letter_spacing(0.5);
        for width in [None, Some(120.4), Some(f32::INFINITY)] {
            assert_eq!(
                TextKey::scaled("AAPL", &style, width, 1.0),
                TextKey::new("AAPL", &style, width)
            );
        }
        assert_ne!(
            TextKey::scaled("AAPL", &style, None, 2.0),
            TextKey::new("AAPL", &style, None)
        );
    }

    #[test]
    fn every_shaping_input_separates_keys_and_paint_inputs_do_not() {
        let base = TextStyle::default();
        let key = |style: &TextStyle| TextKey::new("hello", style, Some(100.0));
        let variants = [
            TextStyle {
                font_size: 14.1,
                ..base
            },
            base.letter_spacing(0.5),
            base.line_height(1.2),
            base.weight(FontWeight::Bold),
            base.italic(),
            base.shaping(TextShaping::Basic),
            base.shaping(TextShaping::Numeric),
            base.overflow(TextOverflow::Visible),
            base.max_lines(3),
            base.font_family("Inter"),
        ];
        for variant in &variants {
            assert_ne!(key(variant), key(&base), "{variant:?}");
            assert_ne!(
                word(key(variant)),
                word(key(&base)),
                "every shaping input reaches the hashed word: {variant:?}"
            );
        }
        assert_ne!(
            TextKey::new("hellp", &base, None),
            TextKey::new("hello", &base, None)
        );
        let painted = base
            .color(Color::RED)
            .underline()
            .align(Align2::CENTER_CENTER);
        assert_eq!(key(&painted), key(&base));
    }

    /// The key holds the family's interned id, not a 64-bit hash of its
    /// name, so building a key hashes the content and no family string.
    #[test]
    fn the_family_is_not_hashed_per_lookup() {
        assert_eq!(std::mem::size_of::<TextKey>(), 48);
        let first = TextKey::new("x", &TextStyle::default().font_family("Inter"), None);
        let again = TextKey::new(
            "x",
            &TextStyle::default().font_family(String::from("Inter")),
            None,
        );
        assert_eq!(first, again, "one name is one family across interns");
    }

    #[test]
    fn width_lanes() {
        let wrap = TextStyle::default();
        assert_eq!(TextKey::new("a", &wrap, None).width(), WidthKey::Unbounded);
        assert_eq!(
            TextKey::new("a", &wrap, Some(f32::INFINITY)).width(),
            WidthKey::Unbounded
        );
        assert_eq!(
            TextKey::new("a", &wrap, Some(100.4)).width(),
            WidthKey::Bin(100)
        );
        assert_eq!(
            TextKey::new("a", &wrap, Some(100.6)).width(),
            WidthKey::Bin(101)
        );
        let single = TextStyle::default().max_lines(1);
        assert_eq!(
            TextKey::new("a", &single, Some(100.4)).width(),
            WidthKey::Unbounded
        );
        let ellipsis = TextStyle::default().single_line();
        assert_eq!(
            TextKey::new("a", &ellipsis, Some(100.4)).width(),
            WidthKey::Exact(100.4_f32.to_bits())
        );
        assert_eq!(
            TextKey::scaled("a", &wrap, Some(100.4), 2.0).width(),
            WidthKey::Bin(201)
        );
    }

    // ---- the cache ----

    #[test]
    fn a_hit_compares_content() {
        let system = system();
        let cache = ShapedTextCache::new();
        let style = TextStyle::default();
        let key = TextKey::new("alpha", &style, None);
        let shaped = Arc::new(fresh(&system, "alpha", &style, None));
        cache.insert(key, "alpha", &style, shaped, cache.generation());
        // A bounded request is served from the `Unbounded` entry when the
        // label fits, so that probe compares the content too.
        let bounded = TextKey::new("alpha", &style, Some(400.0));
        assert!(cache.get(key, "alpha", &style).is_some());
        assert!(
            cache.get(bounded, "alpha", &style).is_some(),
            "anchor: alpha fits at 400"
        );
        // The same keys with other content stand for a hash collision.
        assert!(cache.get(key, "omega", &style).is_none());
        assert!(cache.get(bounded, "omega", &style).is_none());
        assert_eq!((cache.hit_count(), cache.miss_count()), (2, 2));
    }

    #[test]
    fn an_insert_from_an_older_generation_is_dropped() {
        let system = system();
        let cache = ShapedTextCache::new();
        let style = TextStyle::default();
        let generation = cache.generation();
        cache.invalidate();
        // An unbounded shape, and a wrapped one that also goes under its
        // laid-out width: no lane takes a shape from the old font db.
        let wrapping = "the quick brown fox jumps over the lazy dog";
        for (text, width) in [("stale", None), (wrapping, Some(140.0))] {
            let key = TextKey::new(text, &style, width);
            let shaped = Arc::new(fresh(&system, text, &style, width));
            if let Some(width) = width {
                assert!(
                    shaped.laid_out_alias(&style, width).is_some(),
                    "anchor: {text:?} has a laid-out alias at {width}"
                );
            }
            cache.insert(key, text, &style, shaped, generation);
            assert!(cache.get(key, text, &style).is_none(), "{text:?}");
        }
        assert!(cache.is_empty());
        assert_eq!(cache.generation(), generation + 1);
    }

    #[test]
    fn invalidate_drops_every_entry() {
        let system = system();
        let cache = ShapedTextCache::new();
        let style = TextStyle::default();
        let _ = shape_cached(&system, &cache, "kept until a font load", &style, None, 1.0);
        assert_eq!(cache.len(), 1);
        cache.invalidate();
        assert!(cache.is_empty());
    }

    // ---- canonicalization ----

    #[test]
    fn a_label_that_fits_is_one_entry_for_every_width() {
        let system = system();
        let cache = ShapedTextCache::new();
        let style = TextStyle::default();
        let first = shapes(|| {
            let _ = shape_cached(&system, &cache, "label 7", &style, Some(400.0), 1.0);
        });
        assert_eq!(first, 1);
        let sweep = shapes(|| {
            for step in 0..100 {
                let width = 401.0 + step as f32;
                let _ = shape_cached(&system, &cache, "label 7", &style, Some(width), 1.0);
            }
            let _ = shape_cached(&system, &cache, "label 7", &style, None, 1.0);
        });
        assert_eq!(sweep, 0);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn a_served_shape_equals_a_fresh_shape_at_the_requested_width() {
        let system = system();
        let cache = ShapedTextCache::new();
        let text = "AAPL 187.42";
        let styles = [
            TextStyle::default(),
            TextStyle::default().letter_spacing(0.75),
            TextStyle::default()
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
            TextStyle::default().single_line(),
            TextStyle::default().max_lines(1),
        ];
        for style in &styles {
            let unbounded = shape_cached(&system, &cache, text, style, None, 1.0);
            let natural = unbounded.size.width;
            // Widths it fits (served from the one entry), then narrower
            // ones (their own entries), then the wide ones again.
            for width in [
                natural,
                natural + 0.4,
                natural + 37.0,
                natural - 1.0,
                natural / 2.0,
                0.0,
                natural,
            ] {
                let served = shape_cached(&system, &cache, text, style, Some(width), 1.0);
                let reference = fresh(&system, text, style, Some(width));
                assert_same_layout(&served, &reference, &format!("{style:?} at {width}"));
            }
        }
    }

    /// Every line of these fits the width and none wraps, so only the
    /// ellipsis search's own test, a positive width and at most `max_lines`
    /// lines, tells the unbounded shape from the shape at the width: the
    /// search cuts three source lines to two, and an empty line to nothing
    /// at zero width. The unbounded shape of the three lines is cut too
    /// (it keeps its two-line budget with no width), and a cut shape is
    /// never shared: the width's own search decides.
    #[test]
    fn a_multi_line_ellipsis_label_the_search_would_cut_is_not_shared() {
        let system = system();
        let style = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        for (text, width, cut) in [("one\ntwo\nthree", 400.0, true), ("\n", 0.0, false)] {
            let cache = ShapedTextCache::new();
            let unbounded = shape_cached(&system, &cache, text, &style, None, 1.0);
            assert!(
                !unbounded.fit.wrapped
                    && unbounded.fit.truncated == cut
                    && unbounded.fit.untracked_width <= width,
                "anchor: {text:?} fits {width} unwrapped: {:?}",
                unbounded.fit
            );
            let reference = fresh(&system, text, &style, Some(width));
            assert!(
                reference.fit.truncated,
                "anchor: the search cuts {text:?} at {width}"
            );
            let mut served = None;
            let shaped = shapes(|| {
                served = Some(shape_cached(
                    &system,
                    &cache,
                    text,
                    &style,
                    Some(width),
                    1.0,
                ));
            });
            assert_same_layout(
                &served.expect("served"),
                &reference,
                &format!("{text:?} at {width}"),
            );
            assert_eq!(shaped, 1, "{text:?} at {width}");
        }
    }

    #[test]
    fn right_to_left_text_is_never_shared_across_widths() {
        let system = system();
        let cache = ShapedTextCache::new();
        let style = TextStyle::default();
        let _ = shape_cached(&system, &cache, HEBREW, &style, Some(400.0), 1.0);
        let mut served = None;
        let reshaped = shapes(|| {
            served = Some(shape_cached(
                &system,
                &cache,
                HEBREW,
                &style,
                Some(300.0),
                1.0,
            ));
        });
        assert_eq!(reshaped, 1);
        let reference = fresh(&system, HEBREW, &style, Some(300.0));
        assert_same_layout(&served.expect("shaped"), &reference, "rtl at 300");
    }

    // ---- laid-out aliases ----

    /// Layout shapes at its constraint; render and damage then ask at the
    /// laid-out width, `min(constraint, size.width)` (`TextElement` clamps
    /// to its constraint). Returns the shapes that second request made and
    /// checks it served the fresh shape at that width.
    fn second_request_at_laid_out_width(
        system: &Mutex<TextSystem>,
        text: &str,
        style: &TextStyle,
        constraint: f32,
    ) -> u64 {
        let cache = ShapedTextCache::new();
        let at_constraint = shape_cached(system, &cache, text, style, Some(constraint), 1.0);
        let laid_out = at_constraint.size.width.min(constraint);
        let mut served = None;
        let shaped = shapes(|| {
            served = Some(shape_cached(
                system,
                &cache,
                text,
                style,
                Some(laid_out),
                1.0,
            ));
        });
        assert_same_layout(
            &served.expect("served"),
            &fresh(system, text, style, Some(laid_out)),
            &format!("{text:?} at its laid-out width {laid_out}"),
        );
        shaped
    }

    #[test]
    fn a_wrapped_shape_serves_its_laid_out_width() {
        let system = system();
        let style = TextStyle::default();
        let text = "the quick brown fox jumps over the lazy dog";
        let wrapped = fresh(&system, text, &style, Some(140.0));
        assert!(wrapped.fit.wrapped, "anchor: the text wraps at 140");
        assert_eq!(
            second_request_at_laid_out_width(&system, text, &style, 140.0),
            0
        );
    }

    #[test]
    fn a_truncated_label_serves_its_laid_out_width() {
        let system = system();
        let text = "a label far too long for sixty pixels";

        // Single-line: the kept candidate measures at most 60.5, and sizes
        // are whole pixels, so the laid-out width is at most 60: the alias
        // lane, never layout's own.
        let single = TextStyle::default().single_line();
        let truncated = fresh(&system, text, &single, Some(60.5));
        assert!(truncated.fit.truncated, "anchor: truncates at 60.5");
        assert!(truncated.size.width <= 60.0);
        assert_eq!(
            second_request_at_laid_out_width(&system, text, &single, 60.5),
            0
        );

        let two_lines = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let truncated = fresh(&system, text, &two_lines, Some(80.5));
        assert!(
            truncated.fit.truncated,
            "anchor: truncates to two lines at 80.5"
        );
        assert_eq!(
            second_request_at_laid_out_width(&system, text, &two_lines, 80.5),
            0
        );
    }

    #[test]
    fn wrapped_right_to_left_text_has_no_alias() {
        let system = system();
        let style = TextStyle::default();
        let text = [HEBREW; 8].join(" ");
        let wrapped = fresh(&system, &text, &style, Some(120.0));
        assert!(
            wrapped.fit.wrapped && wrapped.fit.rtl,
            "anchor: rtl text wraps at 120"
        );
        // cosmic-text anchors right-to-left lines at the wrap width, so its
        // glyph positions depend on it: never another width's shape.
        assert_eq!(wrapped.laid_out_alias(&style, 120.0), None);
        let cache = ShapedTextCache::new();
        let _ = shape_cached(&system, &cache, &text, &style, Some(120.0), 1.0);
        assert_eq!(cache.len(), 1);
    }

    /// Letter spacing widens each line after cosmic-text wrapped it, so a
    /// tracked shape can lay out wider than the width it wrapped at. The
    /// wrap is the same only between the widest line and the wrap width;
    /// at the wider laid-out width more words fit on a line.
    #[test]
    fn a_shape_wider_than_its_wrap_width_has_no_alias() {
        let system = system();
        let style = TextStyle::default().letter_spacing(8.0);
        let text = "abcdef mm abcdef";
        let wrapped = fresh(&system, text, &style, Some(60.0));
        let laid_out = wrapped.size.width;
        assert!(
            wrapped.fit.wrapped && laid_out > 60.0,
            "anchor: wraps at 60 and lays out at {laid_out}"
        );
        let reference = fresh(&system, text, &style, Some(laid_out));
        assert_ne!(
            reference.glyph_runs.len(),
            wrapped.glyph_runs.len(),
            "anchor: {laid_out} breaks {text:?} into other lines than 60 does"
        );

        let cache = ShapedTextCache::new();
        let _ = shape_cached(&system, &cache, text, &style, Some(60.0), 1.0);
        let mut served = None;
        let shaped = shapes(|| {
            served = Some(shape_cached(
                &system,
                &cache,
                text,
                &style,
                Some(laid_out),
                1.0,
            ));
        });
        assert_same_layout(
            &served.expect("served"),
            &reference,
            &format!("{text:?} at its laid-out width {laid_out}"),
        );
        assert_eq!(shaped, 1);
        assert_eq!(wrapped.laid_out_alias(&style, 60.0), None);
    }

    /// Text whose unwrapped width lies strictly inside `(lo, hi)`: tiny
    /// glyphs, one `i` at a time (ported from F2's render-cache test).
    fn calibrated_wrap_text(system: &Mutex<TextSystem>, lo: f32, hi: f32) -> (TextStyle, String) {
        let raw_width = |style: &TextStyle, text: &str| -> f32 {
            let buffer = lock_text_system(system).create_buffer(text, style, None);
            let run = buffer.buffer().layout_runs().next().map(|run| run.line_w);
            run.expect("one layout run")
        };
        let mut style = TextStyle {
            font_size: 2.0,
            ..Default::default()
        };
        let step = raw_width(&style, "ii") - raw_width(&style, "i");
        assert!(step > 0.0, "calibration glyph must advance");
        let max_step = (hi - lo) * 0.7;
        if step > max_step {
            style.font_size *= max_step / step;
        }
        let mut prefix = String::from("i");
        loop {
            let text = format!("{prefix} end");
            let total = raw_width(&style, &text);
            if total > lo {
                assert!(total < hi, "overshot ({lo}, {hi}): {total}");
                return (style, text);
            }
            prefix.push('i');
            assert!(prefix.len() < 10_000, "calibration runaway");
        }
    }

    /// F2, kept: painted line breaks at each width match that width's own
    /// fresh shape, whichever width came first.
    #[test]
    fn wrapping_matches_a_fresh_shape_in_either_order() {
        let system = system();
        let (style, text) = calibrated_wrap_text(&system, 101.65, 102.35);
        let lines = |width: f32| fresh(&system, &text, &style, Some(width)).glyph_runs.len();
        assert_eq!(lines(101.0), 2, "anchor: two lines at 101");
        assert_eq!(lines(103.0), 1, "anchor: one line at 103");

        for order in [
            [103.0_f32, 101.6, 102.4, 101.0],
            [101.0, 102.4, 101.6, 103.0],
        ] {
            let cache = ShapedTextCache::new();
            for width in order {
                let served = shape_cached(&system, &cache, &text, &style, Some(width), 1.0);
                assert_same_layout(
                    &served,
                    &fresh(&system, &text, &style, Some(width)),
                    &format!("{width} in {order:?}"),
                );
            }
        }
    }
}
