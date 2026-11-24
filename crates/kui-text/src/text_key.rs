//! The shape cache's key.
//!
//! [`TextKey`] holds every input that changes a shape: the content's hash,
//! the exact font size at the shaping scale, every [`ShapeAttrs`] field
//! (the family as its interned id, letter spacing at the shaping scale),
//! whether the engine's shape is hinted (F-305, which follows the scale as
//! well as the size) and a [`WidthKey`]. An engine's cache (`engine.rs`)
//! keeps the content beside each shape and compares it on every hit.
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
pub(crate) fn ellipsis_truncates(style: &TextStyle) -> bool {
    style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines > 0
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
    /// The lane of an engine request at `max_width_px` whole device
    /// pixels. Ellipsis text keys on its width, other single-line text is
    /// unbounded (`TextBuffer::new` shapes it so), and everything else
    /// wraps at its width. A width past [`MAX_EXACT_PX`] is unbounded.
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
///
/// The fields are held packed, as the words they were hashed as: equality
/// compares five words and the width, whatever the fields are, so a shape
/// attribute added to the key costs a hit nothing to compare (a hit
/// compares keys twice: [`crate::TextEngine`]'s cache finds, then marks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextKey {
    /// The content's hash, then every word below but `width`, hashed when
    /// the key was made. It stands in for the content's hash in equality:
    /// with the other words equal, it is a one-to-one function of that hash
    /// on a 64-bit target (the content's hash is the first word, each
    /// FxHasher step adds a word and multiplies by an odd constant, and its
    /// finish rotates), so two keys are equal exactly when their content
    /// hashes and fields are.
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

impl TextKey {
    /// The key for shaping `content` in `style` at `scale` (font size and
    /// letter spacing multiplied by it, as the shaped style is) at
    /// `max_width_px` whole device pixels ([`WidthKey::Px`]).
    ///
    /// Both structs are destructured without `..` (`Self::unbounded`): a
    /// style field added and not named there does not compile, so no
    /// shaping input can be left out of the key by accident. The family is
    /// an interned id, so the content is the only string hashed.
    #[must_use]
    pub(crate) fn scaled_px(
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
        let sized = u64::from(content_len) | (u64::from(font_size_bits) << 32);
        let shape = ShapeAttrsKey {
            family: family.map_or(0, FontFamily::id),
            letter_spacing_bits: (letter_spacing * scale).to_bits(),
            line_height_bits: line_height.to_bits(),
            max_lines,
            weight: weight.to_numeric(),
            italic: font_style == FontStyle::Italic,
            shaping: shaping as u8,
            overflow: overflow as u8,
            unhinted: !crate::raster::hinting(scale, font_size * scale).is_empty(),
        }
        .words();
        let mut base_hasher = FxHasher::default();
        base_hasher.write_u64(content_hash);
        base_hasher.write_u64(sized);
        for word in shape {
            base_hasher.write_u64(word);
        }
        Self {
            base_hash: base_hasher.finish(),
            sized,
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
        // no two of 20,000 prices share a word, and hashbrown's 7-bit tag
        // (the top bits) takes every value.
        let words: Vec<u64> = (0..20_000)
            .map(|index| word(key(&format!("{index}.25"), &style, None)))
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
        let single = TextStyle::default().max_lines(1);
        assert_eq!(key("a", &single, Some(100)).width(), WidthKey::Unbounded);
        let ellipsis = TextStyle::default().single_line();
        assert_eq!(key("a", &ellipsis, Some(100)).width(), WidthKey::Px(100));
        assert_eq!(WidthKey::Px(100).shaping_width(), Some(100.0));
        assert_eq!(WidthKey::Unbounded.shaping_width(), None);
    }
}
