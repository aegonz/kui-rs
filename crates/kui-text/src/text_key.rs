//! The shape cache's key.
//!
//! [`TextKey`] holds every input that changes a shape: the content's hash,
//! the exact font size at the shaping scale, every [`ShapeAttrs`] field
//! (the family as its interned id, letter spacing at the shaping scale),
//! whether the engine's shape is hinted (F-305, which follows the scale as
//! well as the size) and a [`WidthKey`]. An engine's cache
//! (`shape_cache.rs`) keeps the content beside each shape and compares it
//! on every hit.
//!
//! Width canonicalization: a shape that does not depend on the width is
//! stored once, under [`WidthKey::Unbounded`]. A bounded request takes
//! that entry only when it is exactly the shape the request's width would
//! produce (`ShapedText::fits`), and a miss whose shape equals the
//! unbounded shape is stored there (`ShapedText::equals_unbounded_shape`).
//! So a 1 px resize reshapes no label that fits, while wrapping,
//! right-to-left and truncated text keep one entry per width.

use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;

use crate::family::FontFamily;
use crate::style::{FontStyle, ShapeAttrs, TextOverflow, TextStyle};

/// Whether this style truncates its content from the exact max width
/// (ellipsis rewrite). Mirrors the `TextBuffer::new` ellipsization arms:
/// `Ellipsis` with a line cap of 1 (single-line) or more (multi-line);
/// `max_lines == 0` never truncates.
pub(crate) const fn ellipsis_truncates(style: &TextStyle) -> bool {
    matches!(style.shape.overflow, TextOverflow::Ellipsis) && style.shape.max_lines > 0
}

/// Whether bounded widths for `style` key on [`WidthKey::Px`] rather than
/// collapsing to [`WidthKey::Unbounded`] (single-line `Visible` text is
/// shaped unbounded).
#[inline]
pub(crate) const fn bounds_width(style: &TextStyle) -> bool {
    ellipsis_truncates(style) || style.shape.max_lines != 1
}

/// The width lane of a [`TextKey`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WidthKey {
    /// Shaped without a width: unbounded requests, single-line text that
    /// does not truncate, and every width a fitting label serves.
    Unbounded,
    /// Wrapping or ellipsis text shaped at this width in whole device
    /// pixels ([`TextKey::scaled_px`]). A whole width needs no rounding and
    /// no float bits, so a measure and a paint that hand the engine the
    /// same pixels share one key.
    Px(u32),
}

/// The widest width, in device pixels, a shape is keyed on: past it
/// `px as f32` is no longer exact, and a request is unbounded.
pub const MAX_EXACT_PX: u32 = 1 << 24;

impl WidthKey {
    /// The lane of an engine request at `max_width_px` whole device pixels
    /// when `bounds_width` says whether the style keys on bounded widths
    /// (`ellipsis_truncates(style) || style.shape.max_lines != 1`: single-line
    /// `Visible` text is shaped unbounded). A width past [`MAX_EXACT_PX`]
    /// is unbounded.
    #[inline]
    pub(crate) const fn for_px_bounded(bounds_width: bool, max_width_px: Option<u32>) -> Self {
        match max_width_px {
            Some(px) if px <= MAX_EXACT_PX && bounds_width => Self::Px(px),
            _ => Self::Unbounded,
        }
    }

    /// The width cosmic-text gets for this lane.
    pub(crate) const fn shaping_width(self) -> Option<f32> {
        match self {
            Self::Unbounded => None,
            Self::Px(px) => Some(px as f32),
        }
    }
}

/// The one cache key for shaped text. Colour, decoration and alignment are
/// not in it: they do not change a shape.
///
/// The key is hashed once, when it is made: the packed style words (which
/// [`StyleKeyPrefix`] can precompute once per style and scale), `sized`
/// (content byte length + scaled font size bits), and the content go into
/// `base_hash`, and the key's hash ([`Self::lane_hash`]) is that hash mixed
/// with the width lane, one word. So a lookup, and a second lookup in
/// another lane, hash no field again: the owned engine's cache takes the
/// word's low half as a bucket's tag, and hashing the key ([`Hash`]) writes
/// the word.
///
/// The fields are held packed, as the words they were hashed as: equality
/// compares five words and the width, whatever the fields are, so a shape
/// attribute added to the key costs a hit nothing to compare (a hit
/// compares a key once per lane it reads: [`crate::TextEngine`]'s cache
/// finds the entry, and marking it used follows its index).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextKey {
    /// The style words, `sized`, and content hashed in one `FxHasher` pass
    /// when the key was made. With `(sized, shape)` equal, it is the
    /// content's hash from the style-and-size state (and the cache always
    /// compares the string bytes on every hit).
    base_hash: u64,
    /// The content's length in bytes, and the font size at the shaping
    /// scale's bits above it.
    sized: u64,
    /// The shape attributes, packed ([`ShapeAttrsKey::words`]).
    shape: [u64; 3],
    width: WidthKey,
}

impl Hash for TextKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.lane_hash());
    }
}

/// murmur3's 64-bit finalizer: every input bit reaches every output bit,
/// so a table that takes [`TextKey::lane_hash`] as the hash sees
/// well-spread hashes.
#[inline]
const fn mix64(mut hash: u64) -> u64 {
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^ (hash >> 33)
}

/// [`ShapeAttrs`] as a key's fields, letter spacing at the shaping scale,
/// before the key packs them ([`Self::words`]). The family is its id, 0
/// for none, so it packs into 32 bits of a word rather than an `Option`
/// discriminant and the id.
///
/// `unhinted` is the hinting flag the engine's shape gives its glyphs
/// ([`crate::raster::hinting`]): it follows the scale, not only the size
/// the key holds, so 10 px at 2x and 20 px at 1x, one size in device
/// pixels, are two shapes.
#[derive(Clone, Copy)]
struct ShapeAttrsKey {
    family: u32,
    letter_spacing_bits: u32,
    line_height_bits: u32,
    max_lines: u32,
    weight: u16,
    italic: bool,
    shaping: u8,
    overflow: u8,
    unhinted: bool,
}

impl ShapeAttrsKey {
    /// The fields packed into three words, no two fields sharing a bit:
    /// three hasher steps where one per field took eight, and three
    /// compares where one per field took nine ([`TextKey`] holds the
    /// words). Destructured without `..`, so a field added and not packed
    /// does not compile.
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
            unhinted,
        } = self;
        [
            u64::from(family) | (u64::from(letter_spacing_bits) << 32),
            u64::from(line_height_bits) | (u64::from(max_lines) << 32),
            u64::from(weight)
                | (u64::from(italic) << 16)
                | (u64::from(shaping) << 24)
                | (u64::from(overflow) << 32)
                | (u64::from(unhinted) << 40),
        ]
    }
}

/// Style-and-scale identity for caching ellipsis (`"..."`) metrics on
/// [`crate::TextEngine::shape_style`] misses: exact scaled font size bits,
/// family + scaled letter spacing, and weight/italic/shaping/F-305-hinting
/// bits (`line_height`, `max_lines`, and `overflow` do not affect single-line
/// `"..."` width or reach and are masked out so compatible styles share one
/// cache slot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EllipsisStyleKey {
    font_size_bits: u32,
    /// `shape[0]`: interned family id and scaled letter spacing.
    family_spacing: u64,
    /// `shape[2]` with `overflow` (bits `32..40`) masked out: weight, italic,
    /// shaping mode, and F-305 `unhinted`.
    face_flags: u64,
}

/// Precomputed style half of a [`TextKey`] at one shaping scale, held on each
/// registered style so [`crate::TextEngine::shape`] hits skip style unpacking,
/// float scaling, hinting classification, and the three style hash rounds.
#[derive(Clone)]
pub(crate) struct StyleKeyPrefix {
    /// `FxHasher` after absorbing `shape[0..3]`.
    hasher: FxHasher,
    /// The shape attributes, packed ([`ShapeAttrsKey::words`]) at `scale_bits`.
    shape: [u64; 3],
    /// `scale.to_bits()` this prefix was computed at.
    scale_bits: u32,
    /// `(style.font_size * scale).to_bits()` at `scale_bits`.
    font_size_bits: u32,
}

impl std::fmt::Debug for StyleKeyPrefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StyleKeyPrefix")
            .field("scale_bits", &self.scale_bits)
            .field("font_size_bits", &self.font_size_bits)
            .field("shape", &self.shape)
            .field("style_hash", &self.hasher.finish())
            .finish()
    }
}

impl StyleKeyPrefix {
    /// Pack and pre-hash every shaping field of `style` at `scale`.
    ///
    /// Both structs are destructured without `..`: a style field added and not
    /// named here does not compile, so no shaping input can be left out of the
    /// key by accident. The family is an interned id, so no family string is
    /// hashed.
    #[inline]
    #[must_use]
    pub(crate) fn for_style(style: &TextStyle, scale: f32) -> Self {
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
        let scaled_size = font_size * scale;
        let font_size_bits = scaled_size.to_bits();
        let shape = ShapeAttrsKey {
            family: family.map_or(0, FontFamily::id),
            letter_spacing_bits: (letter_spacing * scale).to_bits(),
            line_height_bits: line_height.to_bits(),
            max_lines,
            weight: weight.to_numeric(),
            italic: font_style == FontStyle::Italic,
            shaping: shaping as u8,
            overflow: overflow as u8,
            unhinted: !crate::raster::hinting(scale, scaled_size).is_empty(),
        }
        .words();
        let mut hasher = FxHasher::default();
        for word in shape {
            hasher.write_u64(word);
        }
        Self {
            hasher,
            shape,
            scale_bits: scale.to_bits(),
            font_size_bits,
        }
    }

    /// `scale.to_bits()` this prefix was built at.
    #[inline]
    #[must_use]
    pub(crate) const fn scale_bits(&self) -> u32 {
        self.scale_bits
    }

    /// Build the [`TextKey`] for `content` and `max_width_px` using this
    /// precomputed style prefix. `bounds_width` must match [`bounds_width`]
    /// for the style.
    #[inline]
    #[must_use]
    pub(crate) fn key(
        &self,
        content: &str,
        max_width_px: Option<u32>,
        bounds_width: bool,
    ) -> TextKey {
        self.key_with_width(
            content,
            WidthKey::for_px_bounded(bounds_width, max_width_px),
        )
    }

    /// Build the [`TextKey`] for `content` and a precomputed [`WidthKey`]
    /// using this precomputed style prefix.
    #[inline]
    #[must_use]
    pub(crate) fn key_with_width(&self, content: &str, width: WidthKey) -> TextKey {
        let content_len = u32::try_from(content.len()).unwrap_or(u32::MAX);
        let sized = u64::from(content_len) | (u64::from(self.font_size_bits) << 32);
        let mut base_hasher = self.hasher.clone();
        base_hasher.write_u64(sized);
        content.hash(&mut base_hasher);
        TextKey {
            base_hash: base_hasher.finish(),
            sized,
            shape: self.shape,
            width,
        }
    }
}

impl TextKey {
    /// The key for shaping `content` in `style` at `scale` (font size and
    /// letter spacing multiplied by it, as the shaped style is) at
    /// `max_width_px` whole device pixels ([`WidthKey::Px`]).
    ///
    /// Built through [`StyleKeyPrefix::for_style`] so `TextEngine::shape(id)`
    /// and `TextEngine::shape_style(&style)` produce bit-identical keys.
    #[inline]
    #[must_use]
    pub(crate) fn scaled_px(
        content: &str,
        style: &TextStyle,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Self {
        StyleKeyPrefix::for_style(style, scale).key(content, max_width_px, bounds_width(style))
    }

    /// The style-and-scale identity for caching ellipsis metrics (`line_height`,
    /// `max_lines`, and `overflow` masked out because `"..."` width/reach does
    /// not depend on them).
    #[inline]
    #[must_use]
    pub(crate) const fn ellipsis_style_key(&self) -> EllipsisStyleKey {
        const OVERFLOW_MASK: u64 = 0xff_u64 << 32;
        EllipsisStyleKey {
            font_size_bits: (self.sized >> 32) as u32,
            family_spacing: self.shape[0],
            face_flags: self.shape[2] & !OVERFLOW_MASK,
        }
    }

    /// Whether this key's content length, scaled font size, and packed shape
    /// attributes (including F-305 hinting) match `prefix` and `content_len`,
    /// without hashing the text.
    #[inline]
    #[must_use]
    pub(crate) const fn matches_prefix(&self, prefix: &StyleKeyPrefix, content_len: u32) -> bool {
        let sized = (content_len as u64) | ((prefix.font_size_bits as u64) << 32);
        self.sized == sized
            && self.shape[0] == prefix.shape[0]
            && self.shape[1] == prefix.shape[1]
            && self.shape[2] == prefix.shape[2]
    }

    /// The word this key hashes as: the fields' hash, made once, mixed
    /// with the width lane (two multiplies, four in a bounded lane; no
    /// field is read again). The engine's shape cache takes its low half as
    /// a bucket's tag.
    #[inline]
    pub(crate) const fn lane_hash(&self) -> u64 {
        let lane = match self.width {
            WidthKey::Unbounded => 0,
            WidthKey::Px(px) => (1 << 32) | px as u64,
        };
        mix64(self.base_hash ^ mix64(lane))
    }

    /// This key's width lane.
    #[must_use]
    pub(crate) const fn width(&self) -> WidthKey {
        self.width
    }

    /// This key in another width lane.
    #[must_use]
    pub(crate) const fn with_width(mut self, width: WidthKey) -> Self {
        self.width = width;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui_types::{Align2, Color};

    use crate::style::{FontWeight, TextShaping};

    /// The key an engine makes for `content` in `style` at `width_px`, at
    /// scale 1.
    fn key(content: &str, style: &TextStyle, width_px: Option<u32>) -> TextKey {
        TextKey::scaled_px(content, style, width_px, 1.0)
    }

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
        let bounded = key("AAPL 187.42", &style, Some(120));
        assert_eq!(bounded.width(), WidthKey::Px(120));
        assert_eq!(word(bounded), word(key("AAPL 187.42", &style, Some(120))));
        // Another lane is another word, and the same word as a key made in
        // that lane: equal keys hash alike.
        let unbounded = bounded.with_width(WidthKey::Unbounded);
        assert_eq!(unbounded, key("AAPL 187.42", &style, None));
        assert_eq!(word(unbounded), word(key("AAPL 187.42", &style, None)));
        assert_ne!(word(unbounded), word(bounded));
        assert_ne!(
            word(key("AAPL 187.42", &style.bold(), None)),
            word(unbounded)
        );
        // Spread well enough for a table that takes the word as the hash:
        // no two of 20,000 prices share a word, and its low 10 bits, a
        // home in 1,024 buckets as the shape cache's table takes it, take
        // every value.
        let words: Vec<u64> = (0..20_000)
            .map(|index| word(key(&format!("{index}.25"), &style, None)))
            .collect();
        let mut distinct = words.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), words.len());
        let mut homes: Vec<u64> = words.iter().map(|word| word & 1_023).collect();
        homes.sort_unstable();
        homes.dedup();
        assert_eq!(homes.len(), 1_024);
    }

    /// Scale multiplies the font size and letter spacing in the key; the
    /// width is in device pixels already, so it is taken as it is.
    #[test]
    fn scale_reaches_the_size_fields_and_not_the_width() {
        let style = TextStyle::default().letter_spacing(0.5);
        let at = |scale: f32, width: Option<u32>| TextKey::scaled_px("AAPL", &style, width, scale);
        assert_ne!(at(2.0, None), at(1.0, None));
        let double = TextStyle {
            font_size: style.font_size * 2.0,
            ..style.letter_spacing(1.0)
        };
        assert_eq!(at(2.0, None), key("AAPL", &double, None));
        assert_eq!(at(2.0, Some(120)).width(), WidthKey::Px(120));
    }

    #[test]
    fn every_shaping_input_separates_keys_and_paint_inputs_do_not() {
        let base = TextStyle::default();
        let keyed = |style: &TextStyle| key("hello", style, Some(100));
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
            assert_ne!(keyed(variant), keyed(&base), "{variant:?}");
            assert_ne!(
                word(keyed(variant)),
                word(keyed(&base)),
                "every shaping input reaches the hashed word: {variant:?}"
            );
        }
        assert_ne!(key("hellp", &base, None), key("hello", &base, None));
        // F-305: one device size and width at four scales. 20 px at 1x is
        // hinted and 10 px at 2x is not, so they are two keys; 16 px at
        // 1.25x and 40 px at 0.5x are hinted too (the device size, not the
        // style's, decides), so they are 20 px at 1x's key.
        let hinted = TextKey::scaled_px("hello", &base.font_size(20.0), Some(100), 1.0);
        let unhinted = TextKey::scaled_px("hello", &base.font_size(10.0), Some(100), 2.0);
        assert_ne!(unhinted, hinted);
        assert_ne!(
            word(unhinted),
            word(hinted),
            "the hinting reaches the hashed word"
        );
        let also_hinted = TextKey::scaled_px("hello", &base.font_size(16.0), Some(100), 1.25);
        assert_eq!(also_hinted, hinted);
        let half = TextKey::scaled_px("hello", &base.font_size(40.0), Some(100), 0.5);
        assert_eq!(half, hinted, "40 px at 0.5x is 20 device px, hinted");
        let painted = base
            .color(Color::RED)
            .underline()
            .align(Align2::CENTER_CENTER);
        assert_eq!(keyed(&painted), keyed(&base));
    }

    /// The key holds the family's interned id, not a 64-bit hash of its
    /// name, so building a key hashes the content and no family string.
    #[test]
    fn the_family_is_not_hashed_per_lookup() {
        assert_eq!(std::mem::size_of::<TextKey>(), 48);
        let first = key("x", &TextStyle::default().font_family("Inter"), None);
        let again = key(
            "x",
            &TextStyle::default().font_family(String::from("Inter")),
            None,
        );
        assert_eq!(first, again, "one name is one family across interns");
    }

    #[test]
    fn width_lanes() {
        let wrap = TextStyle::default();
        assert_eq!(key("a", &wrap, None).width(), WidthKey::Unbounded);
        assert_eq!(key("a", &wrap, Some(100)).width(), WidthKey::Px(100));
        assert_eq!(
            key("a", &wrap, Some(MAX_EXACT_PX + 1)).width(),
            WidthKey::Unbounded,
            "past the exact range"
        );
        let visible = TextStyle::default()
            .max_lines(1)
            .overflow(TextOverflow::Visible);
        assert_eq!(key("a", &visible, Some(100)).width(), WidthKey::Unbounded);
        let label = TextStyle::default().max_lines(1);
        assert_eq!(key("a", &label, Some(100)).width(), WidthKey::Px(100));
        assert_eq!(label, TextStyle::default().single_line());
        assert_eq!(WidthKey::Px(100).shaping_width(), Some(100.0));
        assert_eq!(WidthKey::Unbounded.shaping_width(), None);
    }

    #[test]
    fn style_key_prefix_size_and_matches_prefix_parity() {
        assert_eq!(std::mem::size_of::<StyleKeyPrefix>(), 40);
        let base = TextStyle::default().font_size(14.0).letter_spacing(0.5);
        let p1 = StyleKeyPrefix::for_style(&base, 1.0);
        let p2 = StyleKeyPrefix::for_style(&base, 2.0);
        assert_eq!(p1.scale_bits(), 1.0_f32.to_bits());
        assert_eq!(p2.scale_bits(), 2.0_f32.to_bits());

        let k1 = TextKey::scaled_px("AAPL 187.42", &base, Some(120), 1.0);
        let k2 = TextKey::scaled_px("AAPL 187.42", &base, Some(120), 2.0);
        assert!(k1.matches_prefix(&p1, "AAPL 187.42".len() as u32));
        assert!(!k1.matches_prefix(&p2, "AAPL 187.42".len() as u32));
        assert!(!k1.matches_prefix(&p1, "AAPL".len() as u32));
        assert!(k2.matches_prefix(&p2, "AAPL 187.42".len() as u32));
        assert!(!k2.matches_prefix(&p1, "AAPL 187.42".len() as u32));
    }

    #[test]
    fn ellipsis_style_key_distinguishes_hinting_and_shaping_inputs() {
        assert_eq!(std::mem::size_of::<EllipsisStyleKey>(), 24);
        let base = TextStyle::default().single_line();
        let hinted =
            TextKey::scaled_px("a", &base.font_size(20.0), Some(40), 1.0).ellipsis_style_key();
        let unhinted =
            TextKey::scaled_px("a", &base.font_size(10.0), Some(40), 2.0).ellipsis_style_key();
        assert_ne!(
            hinted, unhinted,
            "20 px @ 1x (hinted) and 10 px @ 2x (unhinted) must not share ellipsis metrics"
        );
        let painted = base.font_size(20.0).color(Color::RED).underline();
        assert_eq!(
            TextKey::scaled_px("other", &painted, Some(80), 1.0).ellipsis_style_key(),
            hinted,
            "paint fields, content, and width do not change ellipsis metrics"
        );
        // R2: line_height, max_lines, and overflow do not affect `"..."` metrics and share a key.
        let different_layout = base
            .font_size(20.0)
            .line_height(1.8)
            .max_lines(3)
            .overflow(TextOverflow::Visible);
        assert_eq!(
            TextKey::scaled_px("other", &different_layout, Some(80), 1.0).ellipsis_style_key(),
            hinted,
            "line_height, max_lines, and overflow do not change ellipsis metrics"
        );
        assert_ne!(
            TextKey::scaled_px(
                "a",
                &base.font_size(20.0).letter_spacing(0.5),
                Some(40),
                1.0
            )
            .ellipsis_style_key(),
            hinted
        );
        assert_ne!(
            TextKey::scaled_px("a", &base.font_size(20.0).bold(), Some(40), 1.0)
                .ellipsis_style_key(),
            hinted
        );
        assert_ne!(
            TextKey::scaled_px("a", &base.font_size(20.0).italic(), Some(40), 1.0)
                .ellipsis_style_key(),
            hinted
        );
        assert_ne!(
            TextKey::scaled_px(
                "a",
                &base.font_size(20.0).shaping(TextShaping::Basic),
                Some(40),
                1.0
            )
            .ellipsis_style_key(),
            hinted
        );
        assert_ne!(
            TextKey::scaled_px(
                "a",
                &base.font_size(20.0).font_family("Inter"),
                Some(40),
                1.0
            )
            .ellipsis_style_key(),
            hinted
        );
    }
}
