//! Glyph rasterization from a face and a glyph key, with no engine.
//!
//! A raster thread keeps a [`GlyphRasterizer`] of its own and the
//! [`RasterFaces`](crate::RasterFaces) of a library, which find the face a
//! key names; it rasterizes with no engine and no lock.

use std::sync::Arc;
use std::time::Duration;

use cosmic_text::{CacheKey, CacheKeyFlags, SwashImage};
use swash::FontRef;
use swash::scale::image::Content;
use swash::scale::outline::Outline;
use swash::scale::{Render, ScaleContext, Scaler, Source};
use swash::zeno::{self, Angle, Command, Fill, Format, PathData, Transform, Vector};

use crate::GlyphKey;
use crate::color_glyph::{
    APPLE_COLOR_EMOJI, APPLE_EMOJI_SIDE_EM, Anchor, CbdtBitmap, CbdtImage, Cblc, ColorClass,
    Resolved, Sbix, choose_strike, drawable, place, reads_as_sbix, unpack,
};
use crate::color_png;
use crate::resample::{KEEP_TEXELS, Resampler};

/// A face of the font library at the weight it draws, as a style
/// resolves it ([`crate::StylePrewarm::face`]).
///
/// A static face is at its own weight whatever weight was asked, a
/// variable face at the asked weight clamped to its `wght` axis, rounded
/// outward to a whole weight (past a fractional axis end it can read up to
/// 1 beyond the axis), so every asked weight a face draws alike makes one
/// key.
///
/// Equal in every engine built from one
/// [`FontLibrary`](crate::FontLibrary). A glyph key names its face by
/// index instead ([`crate::GlyphKey::face_index`]).
///
/// Its fields are private: compare, hash and order it.
///
/// ```
/// fn same_face(a: kui_text::FaceKey, b: kui_text::FaceKey) -> bool {
///     a == b
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn weight(face: kui_text::FaceKey) -> u16 {
///     face.weight.0
/// }
/// ```
///
/// Nor is one made from a cosmic-text key outside the crate:
///
/// ```compile_fail,E0599
/// let _ = kui_text::FaceKey::of;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceKey {
    /// The face's font-database id.
    pub(crate) id: fontdb::ID,
    /// The weight the face draws ([`DrawnWeight`]).
    pub(crate) weight: fontdb::Weight,
}

impl FaceKey {
    /// `font`'s key for a style that asks for `asked`: at the weight the
    /// face draws ([`DrawnWeight`]).
    #[must_use]
    pub(crate) fn drawn(
        font: &cosmic_text::Font,
        db: &fontdb::Database,
        asked: fontdb::Weight,
    ) -> Self {
        Self {
            id: font.id(),
            weight: DrawnWeight::of(font.as_swash(), font.id(), db).at(asked),
        }
    }

    /// The face a glyph cache key names.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn of(key: &CacheKey) -> Self {
        Self {
            id: key.font_id,
            weight: key.font_weight,
        }
    }
}

/// A loaded face a raster thread can rasterize from: cheap to clone,
/// `Send + Sync`. Outside the crate it is only handed to the rasterizer:
///
/// ```
/// fn hand_over(font: &kui_text::RasterFont) -> kui_text::RasterFont {
///     font.clone()
/// }
/// ```
///
/// ```compile_fail,E0624
/// let _ = kui_text::RasterFont::as_swash;
/// ```
#[derive(Clone, Debug)]
pub struct RasterFont(pub(crate) Arc<cosmic_text::Font>);

impl RasterFont {
    /// The face as swash reads it.
    #[must_use]
    pub(crate) fn as_swash(&self) -> swash::FontRef<'_> {
        self.0.as_swash()
    }
}

/// A rasterized glyph: its pixels and where they sit, kept across calls
/// so a warm rasterizer allocates nothing for its pixels.
#[derive(Clone, Default)]
pub struct RasterImage(
    pub(crate) SwashImage,
    /// The colour bitmap strike KUI drew it from (sbix or CBDT, by index),
    /// `None` for any other image: KUI's own label, so no product source
    /// names swash's colour bitmap source.
    pub(crate) Option<u32>,
);

impl RasterImage {
    /// An empty image.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Its width and height in pixels.
    #[must_use]
    pub const fn size(&self) -> [u32; 2] {
        [self.0.placement.width, self.0.placement.height]
    }

    /// Its top-left corner from the glyph's whole-pixel position
    /// ([`crate::GlyphRun::located`]): x right, y down from the baseline.
    #[must_use]
    pub const fn offset(&self) -> [i32; 2] {
        [self.0.placement.left, -self.0.placement.top]
    }

    /// Whether the pixels are colour (four bytes each, R G B A, straight
    /// alpha, sRGB-encoded, as kui-records' `SlotFormat::Rgba8` stores
    /// them) rather than coverage (one byte each).
    #[must_use]
    pub fn is_color(&self) -> bool {
        self.0.content == Content::Color
    }

    /// The pixels, row by row from the top.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.0.data
    }
}

impl std::fmt::Debug for RasterImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RasterImage")
            .field("size", &self.size())
            .field("offset", &self.offset())
            .field("is_color", &self.is_color())
            .finish_non_exhaustive()
    }
}

/// The box an image with `placement` covers from the glyph's whole-pixel
/// position, as `[left, top, right, bottom]` (x right, y down, max
/// exclusive); `None` when it is empty. Saturates at `i32`'s range.
fn box_of(placement: swash::zeno::Placement) -> Option<[i32; 4]> {
    let [width, height] =
        [placement.width, placement.height].map(|v| i32::try_from(v).unwrap_or(i32::MAX));
    (width > 0 && height > 0).then(|| {
        let top = placement.top.saturating_neg();
        [
            placement.left,
            top,
            placement.left.saturating_add(width),
            top.saturating_add(height),
        ]
    })
}

/// A colour glyph KUI could not draw, as [`crate::RasterError::ColorFailed`]
/// lists (an sbix record of a type it does not read, a `dupe` or `flip`
/// past one level, a CBDT record or index subtable it does not read, a PNG
/// in a CBDT strike of 1 to 8 bits a pixel, a record past its table or
/// shorter than its bitmap, an image or the box it draws into past
/// [`MAX_SIDE`](crate::color_glyph::MAX_SIDE) on a side, a PNG past its
/// length cap or that does not decode to its header's size): counted by
/// the raster thread, drawn as nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColorFailed;

/// Un-premultiply swash's colour outline image (it composites COLR layers
/// premultiplied, in sRGB-encoded bytes) into straight alpha, the RGBA
/// texel contract: each colour byte divided by alpha, rounded; a texel of
/// alpha 0 all zero.
pub(crate) fn unpremultiply(pixels: &mut [u8]) {
    for texel in pixels.chunks_exact_mut(4) {
        let a = u32::from(texel[3]);
        if a == 0 {
            texel.fill(0);
            continue;
        }
        for c in &mut texel[..3] {
            *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

/// Render the glyph `key` names with `scaler` into `out`, as cosmic-text
/// does, but for colour bitmaps: returns whether the face has an image for
/// it. A colour outline glyph comes out premultiplied, as swash composites
/// it ([`straighten`] makes it straight). swash's own colour bitmap path
/// is not offered: a colour bitmap face's glyphs are KUI's
/// ([`GlyphRasterizer::bitmap`]), and what KUI's readers do not draw is
/// not handed to swash's unbounded one.
fn render(scaler: &mut Scaler<'_>, key: &CacheKey, out: &mut RasterImage) -> bool {
    // `render_into` resizes the pixels without zeroing what an earlier
    // glyph left; a fresh image (`get_image_uncached`) starts at zero.
    out.0.clear();
    Render::new(&[Source::ColorOutline(0), Source::Outline])
        .format(Format::Alpha)
        .offset(offset_of(key))
        .transform(skew_of(key))
        .render_into(scaler, key.glyph_id, &mut out.0)
}

/// Un-premultiply `image` if it is swash's colour outline composite.
fn straighten(image: &mut SwashImage) {
    if matches!(image.source, Source::ColorOutline(_)) && image.content == Content::Color {
        unpremultiply(&mut image.data);
    }
}

/// What the rasterizer knows of the bitmap face it last drew from.
#[derive(Clone, Copy, Debug)]
struct BitmapFace {
    /// swash's key for the loaded face: unique to it in the process, so a
    /// rasterizer handed faces of two libraries never reads one's facts
    /// for the other's (a fontdb id is unique only in its database).
    key: swash::CacheKey,
    /// Its images are sbix PNGs (else CBDT bitmaps), by swash's rule
    /// ([`reads_as_sbix`]).
    sbix: bool,
    /// Apple Color Emoji: centre-anchored images ([`Anchor::Centre`]).
    apple: bool,
}

/// A colour bitmap glyph as found: its strike and what that strike holds.
#[derive(Clone, Copy, Debug)]
struct Found {
    /// The strike's index in its table, and its ppem.
    strike: u32,
    ppem: u16,
    image: FoundImage,
    anchor: Anchor,
}

/// The image a strike holds for a glyph, read with no decode: its size and
/// origin are what the raster and the ink box both place.
#[derive(Clone, Copy, Debug)]
enum FoundImage {
    /// The sbix record followed.
    Sbix(Resolved),
    /// The CBDT image located: a PNG, or a raw bitmap drawn as coverage.
    Cbdt(CbdtBitmap),
}

impl FoundImage {
    /// Its size in strike pixels; a raw CBDT bitmap's may have a side of 0.
    const fn size(&self) -> [u32; 2] {
        match self {
            Self::Sbix(record) => record.size,
            Self::Cbdt(bitmap) => bitmap.size,
        }
    }

    /// Its bottom-left corner, strike pixels (y up).
    const fn origin(&self) -> [i16; 2] {
        match self {
            Self::Sbix(record) => record.origin,
            Self::Cbdt(bitmap) => bitmap.origin,
        }
    }

    /// A raw bitmap of a 1-8-bit CBDT strike: drawn as coverage.
    const fn coverage(&self) -> bool {
        matches!(self, Self::Cbdt(CbdtBitmap { raw: Some(_), .. }))
    }

    /// A `flip` record: drawn mirrored.
    const fn flip(&self) -> bool {
        matches!(self, Self::Sbix(Resolved { flip: true, .. }))
    }
}

/// Where a colour bitmap draws: its box (`[left, top, right, bottom]`,
/// [`place`]'s) and the size [`drawable`] draws it at.
type Placed = ([i32; 4], [u32; 2]);

impl Found {
    /// Where its image goes for `glyph` at `size` px in `face`, with no
    /// decode: the box [`place`] gives it and the size [`drawable`] draws
    /// it at; the raster and the ink box both read it. `Ok(None)` for a
    /// raw CBDT bitmap with a side of 0, a glyph with no image (`place`
    /// would clamp it to a 1-pixel box); `Err` for a box past the bound.
    fn placed(
        &self,
        face: &FontRef<'_>,
        glyph: u16,
        size: f32,
    ) -> Result<Option<Placed>, ColorFailed> {
        let image = self.image.size();
        if image.contains(&0) {
            return Ok(None);
        }
        let advance = advance_of(face, glyph, size);
        let bounds = place(
            self.anchor,
            size,
            advance,
            self.ppem,
            image,
            self.image.origin(),
        );
        drawable(bounds)
            .map(|to| Some((bounds, to)))
            .ok_or(ColorFailed)
    }
}

/// The colour bitmap path's state: the last face's facts, a decoded image
/// and the resampler, kept so a warm rasterizer reuses their buffers (the
/// PNG decode itself allocates).
#[derive(Default)]
struct ColorBitmaps {
    face: Option<BitmapFace>,
    /// The image decoded at its strike's size: RGBA, or a raw bitmap's
    /// coverage, a byte a pixel.
    decoded: Vec<u8>,
    resampler: Resampler,
    /// A coverage bitmap as RGBA (white, its coverage the alpha), for the
    /// resampler.
    mask: Vec<u8>,
    /// k for Apple Color Emoji, when a test sets one other than
    /// [`APPLE_EMOJI_SIDE_EM`].
    #[cfg(test)]
    side_em: Option<f32>,
    /// The colour class of the face last asked ([`Self::class`]), by
    /// swash's key for it (as [`BitmapFace::key`]).
    class: Option<(swash::CacheKey, ColorClass)>,
    /// The strikes against faces' colour bitmaps (F-783): a face with
    /// [`SLOW_STRIKES`] slow decodes or [`FAILED_STRIKES`] failed ones is
    /// spent. Empty unless a face struck, so a trusted face's glyphs look
    /// at nothing more; a face holds at most `SLOW_STRIKES +
    /// FAILED_STRIKES - 1` (spent, it decodes nothing more).
    struck: Vec<Strike>,
    /// The caller's clock that times large decodes
    /// ([`GlyphRasterizer::with_decode_clock`]); none, no decode is timed.
    clock: Option<DecodeClock>,
    /// The decode time that strikes, when a test sets one other than
    /// [`SLOW_DECODE`]; set, every decode the clock can time is timed.
    #[cfg(test)]
    slow_decode: Option<Duration>,
    /// Images decoded (or tried), for tests.
    #[cfg(test)]
    decodes: u32,
}

/// The slow decodes after which a face's colour bitmaps are no longer
/// drawn (F-783).
///
/// A strike is what a decode cost for nothing or too much, counted by the
/// face, in two bounds. A slow strike is a timed decode that takes
/// [`SLOW_DECODE`] or more ([`TIMED_BYTES`]), drawn or not: each one counts
/// toward this bound. Only a rasterizer given a clock times a decode
/// ([`GlyphRasterizer::with_decode_clock`]); one without counts failed
/// strikes only. A failed strike is an image whose decode fails in
/// less than that: it counts toward [`FAILED_STRIKES`]. An image that did
/// not decode, fast or slow, is struck once: asked again, at another size,
/// it fails at once, with no decode and no strike. A record refused before
/// any decode (a `jpg `, an image past the sides KUI draws, one whose bytes
/// its reader cannot locate) is no strike, nor a box past the bound or a
/// resample: they cost no decode, or follow the size drawn at, not the
/// face. A face is spent at either bound: its colour bitmap glyphs fail at
/// once ([`ColorFailed`]), nothing decoded; a glyph with no image still
/// draws nothing, and its other glyphs draw as before. So a hostile face
/// costs a raster worker, in its rasterizer's life, at most this many slow
/// decodes (about 150 ms each at [`color_png`]'s caps) and
/// [`FAILED_STRIKES`] fast failures (each under [`SLOW_DECODE`], and under
/// about 5 ms untimed), plus decodes under the threshold (a face can keep
/// each one just under it, on every glyph: the worker's chunk budget bounds
/// what that costs a first use).
const SLOW_STRIKES: usize = 3;

/// The failed decodes, each under [`SLOW_DECODE`], after which a face's
/// colour bitmaps are no longer drawn (F-783, [`SLOW_STRIKES`]): a bound of
/// its own, so a damaged but honest face, a few of whose images do not
/// decode, keeps drawing the rest, while a face of undecodable images
/// costs at most this many short decodes.
const FAILED_STRIKES: usize = 16;

/// A strike against a face's colour bitmaps ([`SLOW_STRIKES`],
/// [`FAILED_STRIKES`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Strike {
    face: swash::CacheKey,
    /// The image that did not decode, by its strike and glyph, `None` for
    /// a slow decode that drew.
    failed: Option<(u32, u16)>,
    /// The decode took [`SLOW_DECODE`] or more: a slow strike, failed or
    /// not; else a failed strike.
    slow: bool,
}

/// A timed colour bitmap decode that takes this much of its thread's CPU
/// time, as the caller's [`DecodeClock`] reads it, strikes its face as slow
/// ([`SLOW_STRIKES`]). A PNG at [`color_png`]'s caps (1 MiB) decodes in
/// about 150 ms.
const SLOW_DECODE: Duration = Duration::from_millis(16);

/// The PNG bytes from which a decode is timed ([`SLOW_DECODE`]), 32 KiB;
/// an image of [`TIMED_TEXELS`] or more is timed too. A decode under both
/// cannot take [`SLOW_DECODE`]: inflating costs about 150 ms a MiB of
/// input at worst ([`color_png`]: empty blocks), about 5 ms for 32 KiB,
/// and the image it fills is small. So most glyphs read no clock:
/// Apple Color Emoji's PNGs pass 32 KiB at its largest strike only (53 KB
/// at most, 160 × 160), and its whole raster (find, decode, resample)
/// takes 6 to 20 µs a glyph at 13 to 52 px.
const TIMED_BYTES: usize = 32 << 10;

/// The texels from which a decode is timed ([`TIMED_BYTES`]), 256 × 256:
/// a large image's unfiltering and unpacking cost with its size.
const TIMED_TEXELS: u64 = 256 * 256;

/// The clock a raster thread's [`GlyphRasterizer`] times its large colour
/// bitmap decodes by (F-783).
///
/// It reads the calling thread's CPU time (user and system), or `None`
/// where it cannot be read, so a timed decode counts its own work, not the
/// time its thread waited to run. It is the caller's, handed in by the
/// host that runs the raster thread
/// (`kui_host::app::ui_thread::thread_cpu_time`): the engine's own code
/// reads no clock. A decode it gives no reading for, at its start or its
/// end, is no slow strike: it strikes only by failing.
pub type DecodeClock = fn() -> Option<Duration>;

/// The bytes a rasterizer keeps between glyphs in each of its decoded and
/// coverage images, and in the image it draws into: an RGBA image of the
/// resampler's kept size ([`KEEP_TEXELS`]), past Apple Color Emoji's
/// largest strike. A larger image gives the rest back once drawn: the
/// image a glyph is drawn into before the next glyph is, the one a box is
/// measured in once its box is read.
const KEEP_IMAGE_BYTES: usize = KEEP_TEXELS * 4;

/// Clear `bytes` and give back their capacity past [`KEEP_IMAGE_BYTES`],
/// when they grew past it.
fn give_back(bytes: &mut Vec<u8>) {
    if bytes.capacity() > KEEP_IMAGE_BYTES {
        bytes.clear();
        bytes.shrink_to(KEEP_IMAGE_BYTES);
    }
}

impl ColorBitmaps {
    /// Whether `face`'s image `image` (its strike and glyph) is not to be
    /// decoded: the face is spent ([`SLOW_STRIKES`], [`FAILED_STRIKES`]),
    /// or the image did not decode before.
    fn refused(&self, face: swash::CacheKey, image: (u32, u16)) -> bool {
        if self.struck.is_empty() {
            return false;
        }
        let (mut slow, mut failed) = (0, 0);
        for struck in self.struck.iter().filter(|struck| struck.face == face) {
            if struck.failed == Some(image) {
                return true;
            }
            if struck.slow {
                slow += 1;
            } else {
                failed += 1;
            }
        }
        slow >= SLOW_STRIKES || failed >= FAILED_STRIKES
    }

    /// A strike against `face`'s colour bitmaps: `failed`, the image that
    /// did not decode, or `None` for a slow decode that drew; `slow`, the
    /// decode took [`SLOW_DECODE`] or more ([`SLOW_STRIKES`]), else it
    /// failed fast ([`FAILED_STRIKES`]).
    #[cold]
    fn strike(&mut self, face: swash::CacheKey, failed: Option<(u32, u16)>, slow: bool) {
        self.struck.push(Strike { face, failed, slow });
        let strikes = self
            .struck
            .iter()
            .filter(|struck| struck.face == face && struck.slow == slow)
            .count();
        if slow && strikes == SLOW_STRIKES {
            tracing::warn!(
                face = face.value(),
                "a colour bitmap face is spent: {SLOW_STRIKES} of its images decoded slowly, \
                 and its colour bitmaps draw nothing from now on (F-783)"
            );
        } else if !slow && strikes == FAILED_STRIKES {
            tracing::warn!(
                face = face.value(),
                "a colour bitmap face is spent: {FAILED_STRIKES} of its images did not decode, \
                 and its colour bitmaps draw nothing from now on (F-783)"
            );
        }
    }

    /// Whether a decode that took `took` strikes its face.
    fn slow(&self, took: Duration) -> bool {
        #[cfg(test)]
        let slow = self.slow_decode.unwrap_or(SLOW_DECODE);
        #[cfg(not(test))]
        let slow = SLOW_DECODE;
        took >= slow
    }

    /// `font`'s colour class, read from its tables once while it is the
    /// face asked.
    fn class(&mut self, font: &RasterFont) -> ColorClass {
        let swash = font.as_swash();
        match self.class {
            Some((held, class)) if held == swash.key => class,
            _ => {
                let class = ColorClass::of(&swash);
                self.class = Some((swash.key, class));
                class
            }
        }
    }

    /// `font`'s facts, read once while it is the face drawn from.
    fn face(&mut self, font: &RasterFont) -> BitmapFace {
        let swash = font.as_swash();
        if let Some(face) = self.face.filter(|face| face.key == swash.key) {
            return face;
        }
        let apple = swash
            .localized_strings()
            .find_by_id(swash::StringId::Family, None)
            .is_some_and(|name| name.chars().eq(APPLE_COLOR_EMOJI.chars()));
        let face = BitmapFace {
            key: swash.key,
            sbix: reads_as_sbix(&swash),
            apple,
        };
        self.face = Some(face);
        face
    }

    /// The strike that draws `glyph` at `size` px, and what it holds:
    /// `None` when no strike holds the glyph (or the face's sbix table
    /// cannot be read, so none does), `Err` when the one chosen
    /// holds a record or image KUI does not draw. Both tables are read by
    /// KUI's clamped readers ([`Sbix`], [`Cblc`]): a malformed one costs a
    /// few reads a strike (sbix) or two walks of the table in all (CBDT:
    /// the search, then the chosen strike again). Nothing is decoded: the
    /// image's size and origin come from its record and, for a PNG, its
    /// header.
    fn find(
        &self,
        face: BitmapFace,
        swash: &FontRef<'_>,
        glyph: u16,
        size: f32,
    ) -> Option<Result<Found, ColorFailed>> {
        #[cfg(test)]
        let side_em = self.side_em.unwrap_or(APPLE_EMOJI_SIDE_EM);
        #[cfg(not(test))]
        let side_em = APPLE_EMOJI_SIDE_EM;
        let anchor = if face.apple {
            Anchor::apple(side_em)
        } else {
            Anchor::Origin
        };
        let drawn = anchor.drawn_side(size);
        if face.sbix {
            // An sbix table KUI cannot read (past the file, no `maxp`, or
            // CBLC and CBDT at one offset and no sbix) holds no bitmap: the
            // glyph draws its outline, and CBDT is never read in its place.
            let sbix = Sbix::of(swash)?;
            // A strike of ppem 0 has no scale to draw at: it holds
            // nothing.
            let holding = (0..sbix.strike_count()).filter_map(|index| {
                let (ppem, offset) = sbix.strike(index)?;
                (ppem != 0)
                    .then(|| sbix.record(offset, glyph).map(|_| (index, ppem)))
                    .flatten()
            });
            let index = choose_strike(holding, drawn)?;
            let (ppem, offset) = sbix.strike(index)?;
            Some(match sbix.resolve(offset, glyph) {
                Ok(Some(record)) => Ok(Found {
                    strike: index as u32,
                    ppem,
                    // Centre-anchored only with origin offsets 0, as
                    // Apple's are; any other offset is placed by it.
                    anchor: if record.origin == [0, 0] {
                        anchor
                    } else {
                        Anchor::Origin
                    },
                    image: FoundImage::Sbix(record),
                }),
                Ok(None) | Err(()) => Err(ColorFailed),
            })
        } else {
            // A strike of ppem 0, and an empty slot, hold nothing
            // ([`Cblc::locate`]).
            let cblc = Cblc::of(swash)?;
            let mut budget = cblc.walk_budget();
            let holding = (0..cblc.strike_count()).filter_map(|index| {
                cblc.locate(index, glyph, &mut budget)?;
                Some((index, cblc.strike(index)?.0))
            });
            let index = choose_strike(holding, drawn)?;
            let (ppem, ..) = cblc.strike(index)?;
            let bitmap = match cblc.locate(index, glyph, &mut cblc.walk_budget())? {
                CbdtImage::Png(record) | CbdtImage::Coverage(record) => cblc.read(index, record),
                CbdtImage::Other => None,
            };
            Some(
                bitmap
                    .map(|bitmap| Found {
                        strike: index as u32,
                        ppem,
                        image: FoundImage::Cbdt(bitmap),
                        anchor: Anchor::Origin,
                    })
                    .ok_or(ColorFailed),
            )
        }
    }
}

/// `glyph`'s advance at `size` px in the colour bitmap face `face`, from
/// its `hmtx` through read-fonts, scaled as swash scales it (by `size`
/// over the units per em, or 1 with none): a glyph past the long metrics
/// takes the last one's, and a face with none (or no `hhea`, `hmtx` or
/// `head`) advances 0. swash's own read of a face with no long metrics
/// underflows (swash PR 136).
fn advance_of(face: &FontRef<'_>, glyph: u16, size: f32) -> f32 {
    use read_fonts::tables::{head::Head, hhea::Hhea, hmtx::Hmtx};
    use read_fonts::types::GlyphId;
    use read_fonts::{FontData, FontRead, FontReadWithArgs};
    let table = |tag: &[u8; 4]| face.table(swash::tag_from_bytes(tag)).map(FontData::new);
    let read = || {
        let upem = Head::read(table(b"head")?).ok()?.units_per_em();
        let long = Hhea::read(table(b"hhea")?).ok()?.number_of_h_metrics();
        let advance = Hmtx::read_with_args(table(b"hmtx")?, &long)
            .ok()?
            .advance(GlyphId::new(u32::from(glyph)))?;
        let scale = if upem == 0 {
            1.0
        } else {
            size / f32::from(upem)
        };
        Some(f32::from(advance) * scale)
    };
    read().unwrap_or(0.0)
}

/// The scale from which glyphs are drawn unhinted, whatever their size
/// (F-305).
pub(crate) const UNHINTED_FROM_SCALE: f32 = 1.5;

/// The size in device pixels up to which glyphs below
/// [`UNHINTED_FROM_SCALE`] are hinted (F-305).
pub(crate) const HINTED_UP_TO_PX: f32 = 24.0;

/// The hinting flag of a glyph `size` device pixels tall in text shaped
/// at `scale` (F-305): [`CacheKeyFlags::DISABLE_HINTING`] at a scale of
/// [`UNHINTED_FROM_SCALE`] or more, or above [`HINTED_UP_TO_PX`]; none
/// otherwise, so swash's hinting snaps small text at 1x (F-261). swash
/// 0.2.10 hints vertically only (its `Smooth` mode, linear metrics). The
/// flag changes only the raster: shaping ignores it, so a glyph's advance
/// and position are the same either way.
///
/// Every key the engine makes carries it: a shape's (through its attrs),
/// a numeric table's placement ([`crate::NumericFace::locate`]) and a
/// style's template keys. The legacy `TextBuffer::new` hints every key.
/// An unhinted key also skips swash's hinting instance
/// for its face and size when it is rastered or measured.
#[inline]
#[must_use]
pub(crate) fn hinting(scale: f32, size: f32) -> CacheKeyFlags {
    if scale >= UNHINTED_FROM_SCALE || size > HINTED_UP_TO_PX {
        CacheKeyFlags::DISABLE_HINTING
    } else {
        CacheKeyFlags::empty()
    }
}

/// The weight a face draws an asked weight at, as [`scaler_for`]
/// instances it. A glyph key and a [`FaceKey`] carry this weight, not the
/// asked one, so a face draws one key per glyph however many asked weights
/// resolve to it (F-712): two asked weights in a static face used to
/// raster and store the same bitmap twice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DrawnWeight {
    /// A face with no `wght` axis draws its own weight (the font
    /// database's), whatever was asked.
    Own(fontdb::Weight),
    /// A variable face draws the asked weight within its axis, `min` to
    /// `max`.
    Axis { min: f32, max: f32 },
}

impl DrawnWeight {
    /// The rule of `face`, whose font-database id in `db` is `id`.
    pub(crate) fn of(face: swash::FontRef<'_>, id: fontdb::ID, db: &fontdb::Database) -> Self {
        match face
            .variations()
            .find_by_tag(swash::Tag::from_be_bytes(*b"wght"))
        {
            Some(axis) => Self::Axis {
                min: axis.min_value(),
                max: axis.max_value(),
            },
            None => Self::Own(
                db.face(id)
                    .map_or(fontdb::Weight::NORMAL, |face| face.weight),
            ),
        }
    }

    /// The weight drawn when `asked` is asked: a static face's own; a
    /// variable face's `asked`, or past its axis the axis's end rounded
    /// outward, which the rasterizer clamps back onto the same end.
    pub(crate) fn at(self, asked: fontdb::Weight) -> fontdb::Weight {
        match self {
            Self::Own(own) => own,
            Self::Axis { min, .. } if f32::from(asked.0) < min => {
                fontdb::Weight(min.floor() as u16)
            }
            Self::Axis { max, .. } if f32::from(asked.0) > max => fontdb::Weight(max.ceil() as u16),
            Self::Axis { .. } => asked,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Scalers set up on this thread ([`scaler_for`]; tests).
    static SCALERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Scalers set up on this thread so far ([`scaler_for`]; tests).
#[cfg(test)]
pub(crate) fn scalers_built() -> u64 {
    SCALERS.with(std::cell::Cell::get)
}

/// The scaler `key` rasters with: its size, its hinting and, for a
/// variable face, its weight, as cosmic-text sets them. A face with no
/// weight axis is given no coordinates, where cosmic-text leaves those
/// the context's last face had (swash keeps them for a builder that
/// sets none): a static face's hinting cache key stays the same, and a
/// variable face's other axes take no stale weight. No test shows the
/// difference in pixels: that needs a variable face with no weight axis,
/// which neither the bundled faces nor the host's curated ones are.
fn scaler_for<'a>(
    context: &'a mut ScaleContext,
    font: &'a RasterFont,
    key: &CacheKey,
) -> Scaler<'a> {
    #[cfg(test)]
    SCALERS.with(|built| built.set(built.get() + 1));
    let face = font.as_swash();
    let weight_axis = face
        .variations()
        .find_by_tag(swash::Tag::from_be_bytes(*b"wght"));
    let mut builder = context
        .builder(face)
        .size(f32::from_bits(key.font_size_bits))
        .hint(!key.flags.contains(CacheKeyFlags::DISABLE_HINTING));
    builder = match weight_axis {
        Some(axis) => builder.normalized_coords(face.variations().normalized_coords([(
            swash::Tag::from_be_bytes(*b"wght"),
            f32::from(key.font_weight.0).clamp(axis.min_value(), axis.max_value()),
        )])),
        None => builder.normalized_coords(std::iter::empty::<i16>()),
    };
    builder.build()
}

/// The subpixel offset `key` is drawn at: its bins, whole for a pixel font.
fn offset_of(key: &CacheKey) -> Vector {
    if key.flags.contains(CacheKeyFlags::PIXEL_FONT) {
        Vector::new(key.x_bin.as_float().round(), key.y_bin.as_float().round())
    } else {
        Vector::new(key.x_bin.as_float(), key.y_bin.as_float())
    }
}

/// The slant a synthesized italic draws with.
fn skew_of(key: &CacheKey) -> Option<Transform> {
    key.flags
        .contains(CacheKeyFlags::FAKE_ITALIC)
        .then(|| Transform::skew(Angle::from_degrees(14.0), Angle::from_degrees(0.0)))
}

/// The box the outline of `key` rasters into, as [`GlyphRasterizer::ink_box`]
/// gives it for a face of outlines alone, through `scaler` (set up for
/// `key`'s face, size, weight and hinting): what `rasterize` does short of
/// drawing, the outline as scaled and slanted, its bounds moved by the
/// subpixel offset and rounded out to whole pixels (y up). Scaling an
/// outline keeps nothing in the scaler, so one scaler serves every key it
/// was set up for (F-860).
fn outline_box(scaler: &mut Scaler<'_>, outline: &mut Outline, key: &CacheKey) -> Option<[i32; 4]> {
    if !scaler.has_outlines() || !scaler.scale_outline_into(key.glyph_id, outline) {
        return None;
    }
    if let Some(skew) = skew_of(key) {
        outline.transform(&skew);
    }
    let bounds = zeno::bounds(outline.path(), Fill::NonZero, None);
    let offset = offset_of(key);
    let (left, bottom) = (
        (bounds.min.x + offset.x).floor(),
        (bounds.min.y + offset.y).floor(),
    );
    let (right, top) = (
        (bounds.max.x + offset.x).ceil(),
        (bounds.max.y + offset.y).ceil(),
    );
    let (width, height) = ((right - left) as u32, (top - bottom) as u32);
    box_of(swash::zeno::Placement {
        left: left as i32,
        top: (bottom + height as f32) as i32,
        width,
        height,
    })
}

/// The x-extent [`GlyphRasterizer::band_extent`] gives `key` within the
/// rows `[lo, hi]`, through `scaler` (set up for `key`'s face, size and
/// weight, unhinted; `key` carries the no-hinting flag). Like
/// [`outline_box`], it keeps nothing in the scaler (F-860).
fn outline_band(
    scaler: &mut Scaler<'_>,
    outline: &mut Outline,
    key: &CacheKey,
    lo: f32,
    hi: f32,
) -> Option<[f32; 2]> {
    // Each curve is flattened into this many lines: at text sizes the
    // chord strays a few hundredths of a pixel from the curve.
    const STEPS: u16 = 16;
    if scaler.has_color_outlines()
        || scaler.has_color_bitmaps()
        || !scaler.has_outlines()
        || !scaler.scale_outline_into(key.glyph_id, outline)
    {
        return None;
    }
    if let Some(skew) = skew_of(key) {
        outline.transform(&skew);
    }
    let offset = offset_of(key);
    let (lo, hi) = (lo - offset.y, hi - offset.y);
    let mut span = [f32::INFINITY, f32::NEG_INFINITY];
    let mut take = |from: Vector, to: Vector| {
        if (from.y < lo && to.y < lo) || (from.y > hi && to.y > hi) {
            return;
        }
        let (enter, leave) = if from.y == to.y {
            (0.0, 1.0)
        } else {
            let rise = to.y - from.y;
            let (at_lo, at_hi) = ((lo - from.y) / rise, (hi - from.y) / rise);
            (at_lo.min(at_hi).max(0.0), at_lo.max(at_hi).min(1.0))
        };
        if enter <= leave {
            for along in [enter, leave] {
                let x = from.x + (to.x - from.x) * along;
                span = [span[0].min(x), span[1].max(x)];
            }
        }
    };
    let (mut start, mut at) = (Vector::ZERO, Vector::ZERO);
    for command in outline.path().commands() {
        match command {
            Command::MoveTo(point) => (start, at) = (point, point),
            Command::LineTo(point) => {
                take(at, point);
                at = point;
            }
            Command::QuadTo(control, end) => {
                let mut last = at;
                for step in 1..=STEPS {
                    let along = f32::from(step) / f32::from(STEPS);
                    let rest = 1.0 - along;
                    let point =
                        at * (rest * rest) + control * (2.0 * rest * along) + end * (along * along);
                    take(last, point);
                    last = point;
                }
                at = end;
            }
            Command::CurveTo(first, second, end) => {
                let mut last = at;
                for step in 1..=STEPS {
                    let along = f32::from(step) / f32::from(STEPS);
                    let rest = 1.0 - along;
                    let point = at * (rest * rest * rest)
                        + first * (3.0 * rest * rest * along)
                        + second * (3.0 * rest * along * along)
                        + end * (along * along * along);
                    take(last, point);
                    last = point;
                }
                at = end;
            }
            Command::Close => {
                take(at, start);
                at = start;
            }
        }
    }
    (span[0] <= span[1]).then(|| [span[0] + offset.x, span[1] + offset.x])
}

/// The face `key` names in `faces` (sorted by face index, as the engine
/// keeps them).
pub(crate) fn face_of(faces: &[(u16, RasterFont)], key: GlyphKey) -> Option<&RasterFont> {
    (faces.binary_search_by_key(&key.face_index(), |(face, _)| *face))
        .ok()
        .map(|at| &faces[at].1)
}

/// `key` with no hinting.
fn unhinted(mut key: CacheKey) -> CacheKey {
    key.flags.insert(CacheKeyFlags::DISABLE_HINTING);
    key
}

/// One scaler measuring a run of glyph keys (F-860), from
/// [`GlyphRasterizer::box_run`] or [`GlyphRasterizer::band_run`]: what a
/// scaler is set up from ([`scaler_for`]) is a key's face, size, weight
/// and hinting, and scaling an outline keeps nothing in the scaler, so
/// each key it serves measures the same to the bit as through a scaler of
/// its own. Its glyph, subpixel bins and slant are applied per key.
pub(crate) struct OutlineRun<'a> {
    scaler: Scaler<'a>,
    outline: &'a mut Outline,
    id: fontdb::ID,
    /// The key it was set up for.
    lead: GlyphKey,
    /// Whether it measures boxes, hinted as their keys say (else band
    /// extents, unhinted).
    hinted: bool,
}

impl OutlineRun<'_> {
    /// Whether it measures `key` as a scaler of its own would: `key`
    /// shares its face, size and weight, and, for boxes, hinting.
    #[inline]
    pub(crate) fn serves(&self, key: GlyphKey) -> bool {
        let hinting = |key: GlyphKey| key.flags().contains(CacheKeyFlags::DISABLE_HINTING);
        let lead = self.lead;
        lead.face_index() == key.face_index()
            && lead.font_size().to_bits() == key.font_size().to_bits()
            && lead.weight() == key.weight()
            && (!self.hinted || hinting(lead) == hinting(key))
    }

    /// [`GlyphRasterizer::ink_box`] of `key`, a key it serves, from a box
    /// run. Out of line: a pass's loop calls it on a miss only.
    #[inline(never)]
    pub(crate) fn ink_box(&mut self, key: GlyphKey) -> Option<[i32; 4]> {
        debug_assert!(self.hinted && self.serves(key), "a box run's key");
        outline_box(&mut self.scaler, self.outline, &key.cache_key(self.id))
    }

    /// Whether the outline of `key`, a key it serves, scales: false for a
    /// glyph the face does not hold or whose outline does not read, true
    /// for one with no contour. [`Self::ink_box`] gives none of them a box.
    #[cold]
    pub(crate) fn scales(&mut self, key: GlyphKey) -> bool {
        debug_assert!(self.serves(key), "a key the run serves");
        self.scaler.scale_outline_into(key.glyph_id(), self.outline)
    }

    /// [`GlyphRasterizer::band_extent`] of `key`, a key it serves, from a
    /// band run. Out of line, as [`Self::ink_box`].
    #[inline(never)]
    pub(crate) fn band_extent(&mut self, key: GlyphKey, lo: f32, hi: f32) -> Option<[f32; 2]> {
        debug_assert!(!self.hinted && self.serves(key), "a band run's key");
        let key = unhinted(key.cache_key(self.id));
        outline_band(&mut self.scaler, self.outline, &key, lo, hi)
    }
}

/// Rasterizes glyphs with no `FontSystem`: one per raster thread.
///
/// It is handed to [`crate::RasterFaces::rasterize`] with each glyph key.
/// Outside this crate it takes no cosmic-text key, and no face beside a
/// key, so a key is never drawn from a face it does not name:
///
/// ```compile_fail,E0624
/// let _ = kui_text::GlyphRasterizer::rasterize_key;
/// ```
///
/// ```compile_fail,E0624
/// let _ = kui_text::GlyphRasterizer::rasterize;
/// ```
#[derive(Default)]
pub struct GlyphRasterizer {
    context: ScaleContext,
    /// The outline [`Self::ink_box`] measures, kept so a warm measure
    /// allocates nothing.
    outline: Outline,
    /// The image [`Self::ink_box`] draws a colour glyph into.
    image: RasterImage,
    /// Colour bitmap glyphs (sbix, CBDT): KUI's own strike choice, record
    /// reader, placement and resample (`crate::color_glyph`).
    color: ColorBitmaps,
}

impl GlyphRasterizer {
    /// A rasterizer with empty scaling caches, which times no decode.
    ///
    /// A face's colour bitmaps strike it only by failing; a raster thread's
    /// rasterizer is [`Self::with_decode_clock`]'s.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A rasterizer with empty scaling caches that times its large colour
    /// bitmap decodes by `clock` (F-783).
    ///
    /// `clock` reads the raster thread's CPU time: a decode that takes 16 ms
    /// of it strikes its face as slow, and three such decodes spend the
    /// face.
    #[must_use]
    pub fn with_decode_clock(clock: DecodeClock) -> Self {
        let mut rasterizer = Self::default();
        rasterizer.color.clock = Some(clock);
        rasterizer
    }

    /// Whether this rasterizer times its large colour bitmap decodes: made
    /// by [`Self::with_decode_clock`].
    #[must_use]
    pub fn times_decodes(&self) -> bool {
        self.color.clock.is_some()
    }

    /// Rasterize the glyph `key` names from `font` into `out`, as
    /// cosmic-text's `SwashCache::get_image_uncached` does (its
    /// `swash_image`, over a handed-over face). Returns `false`, leaving
    /// `out` cleared, when the glyph has no image (a space).
    ///
    /// `font` must be the face `key` names.
    ///
    /// A glyph of a colour bitmap face (sbix, CBDT) that some strike holds
    /// is drawn by KUI ([`Self::bitmap`]), straight-alpha sRGB RGBA (a
    /// 1-8-bit CBDT strike's as coverage); one it cannot draw is
    /// [`ColorFailed`]. Any other glyph is swash's, as cosmic-text draws
    /// it, a colour outline un-premultiplied, but never from swash's own
    /// colour bitmap path: a glyph no strike holds is drawn from its
    /// outline, if it has one (a face swash reads as sbix whose `sbix`
    /// table KUI cannot read holds none: [`crate::color_glyph`]), and a
    /// COLR face's bitmaps draw nothing.
    ///
    /// `out` keeps its pixels' capacity from glyph to glyph, up to an RGBA
    /// image of the resampler's kept size: a larger one, the last glyph's
    /// result, is given back before this glyph is drawn.
    ///
    /// A face [`SLOW_STRIKES`] of whose images decoded slowly (timed by
    /// [`Self::with_decode_clock`]'s clock), or [`FAILED_STRIKES`] of whose
    /// images did not decode, is spent for this rasterizer: its colour
    /// bitmap glyphs fail with nothing decoded (F-783), and an image that
    /// did not decode fails at once when asked again.
    ///
    /// # Errors
    ///
    /// [`ColorFailed`], with `out` cleared.
    pub(crate) fn rasterize(
        &mut self,
        font: &RasterFont,
        key: CacheKey,
        out: &mut RasterImage,
    ) -> Result<bool, ColorFailed> {
        debug_assert_eq!(font.0.id(), key.font_id, "the face the key names");
        out.1 = None;
        give_back(&mut out.0.data);
        if self.color.class(font) == ColorClass::Bitmap
            && let Some(drawn) = self.bitmap(font, &key, out)
        {
            return drawn;
        }
        let mut scaler = scaler_for(&mut self.context, font, &key);
        let drawn = render(&mut scaler, &key, out);
        if drawn {
            straighten(&mut out.0);
        }
        Ok(drawn)
    }

    /// Draw `key`'s colour bitmap glyph into `out` at its box
    /// ([`place`]): its strike's PNG (or CBDT bitmap) decoded at the
    /// strike's own size, then resampled (mirrored for a `flip` record) to
    /// the box; a raw bitmap of a 1-8-bit CBDT strike as coverage, through
    /// the same resample. `None` when no strike holds the glyph.
    fn bitmap(
        &mut self,
        font: &RasterFont,
        key: &CacheKey,
        out: &mut RasterImage,
    ) -> Option<Result<bool, ColorFailed>> {
        let drawn = self.draw_bitmap(font, key, out);
        give_back(&mut self.color.decoded);
        // A guard: a raw bitmap is at most 255 × 255, so its mask stays
        // within what is kept.
        give_back(&mut self.color.mask);
        drawn
    }

    /// [`Self::bitmap`]'s drawing, its buffers left as they grew.
    fn draw_bitmap(
        &mut self,
        font: &RasterFont,
        key: &CacheKey,
        out: &mut RasterImage,
    ) -> Option<Result<bool, ColorFailed>> {
        out.0.clear();
        let face = self.color.face(font);
        let swash = font.as_swash();
        let size = f32::from_bits(key.font_size_bits);
        // A record refused here costs no decode: no strike.
        let found = match self.color.find(face, &swash, key.glyph_id, size)? {
            Ok(found) => found,
            Err(failed) => return Some(Err(failed)),
        };
        // A box past the bound fails before anything is decoded.
        let (bounds, to) = match found.placed(&swash, key.glyph_id, size) {
            Ok(Some(placed)) => placed,
            Ok(None) => return Some(Ok(false)),
            Err(failed) => return Some(Err(failed)),
        };
        // A spent face's image is not decoded, nor one that did not decode
        // before.
        let id = (found.strike, key.glyph_id);
        if self.color.refused(face.key, id) {
            return Some(Err(ColorFailed));
        }
        let image = found.image.size();
        // The bytes its reader located: a PNG, or a raw bitmap's bits.
        let (bytes, raw) = match found.image {
            FoundImage::Sbix(record) => (Sbix::of(&swash).and_then(|sbix| sbix.png(&record)), None),
            FoundImage::Cbdt(bitmap) => (
                Cblc::of(&swash).and_then(|cblc| cblc.data(&bitmap)),
                bitmap.raw,
            ),
        };
        let Some(bytes) = bytes else {
            // Bytes the reader cannot locate cost no decode: no strike, as
            // for a record refused before any decode.
            self.color.decoded.clear();
            return Some(Err(ColorFailed));
        };
        #[cfg(test)]
        {
            self.color.decodes += 1;
        }
        let timed =
            bytes.len() >= TIMED_BYTES || u64::from(image[0]) * u64::from(image[1]) >= TIMED_TEXELS;
        #[cfg(test)]
        let timed = timed || self.color.slow_decode.is_some();
        // The caller's clock, read for a timed decode only.
        let start = self
            .color
            .clock
            .filter(|_| timed)
            .and_then(|clock| Some((clock, clock()?)));
        let decoded = &mut self.color.decoded;
        // KUI's own decode of the bytes its reader located: a PNG to the
        // size its header gave, a raw bitmap unpacked to its metrics' size.
        let decoded_ok = match raw {
            None => color_png::decode(bytes, decoded) == Some(image),
            Some(raw) => unpack(bytes, image, raw, decoded),
        };
        let took = start
            .map(|(clock, then)| clock().map_or(Duration::ZERO, |now| now.saturating_sub(then)));
        if !decoded_ok {
            // A failure holds nothing to draw; a slow one counts as slow.
            decoded.clear();
            let slow = took.is_some_and(|took| self.color.slow(took));
            self.color.strike(face.key, Some(id), slow);
            return Some(Err(ColorFailed));
        }
        if took.is_some_and(|took| self.color.slow(took)) {
            // Drawn, and a strike all the same.
            self.color.strike(face.key, None, true);
        }
        let ColorBitmaps {
            decoded,
            resampler,
            mask,
            ..
        } = &mut self.color;
        let coverage = found.image.coverage();
        let pixels: &[u8] = if coverage {
            // Coverage resamples as white whose alpha is the coverage.
            mask.clear();
            for &coverage in decoded.iter() {
                mask.extend_from_slice(&[255, 255, 255, coverage]);
            }
            mask
        } else {
            decoded
        };
        if !resampler.resample(pixels, image, found.image.flip(), to, &mut out.0.data) {
            return Some(Err(ColorFailed));
        }
        if coverage {
            // Back to one byte a pixel: the alpha.
            let texels = out.0.data.len() / 4;
            for at in 0..texels {
                out.0.data[at] = out.0.data[at * 4 + 3];
            }
            out.0.data.truncate(texels);
        }
        let [left, top, ..] = bounds;
        out.0.placement = swash::zeno::Placement {
            left,
            top: -top,
            width: to[0],
            height: to[1],
        };
        out.0.content = if coverage {
            Content::Mask
        } else {
            Content::Color
        };
        out.1 = Some(found.strike);
        Some(Ok(true))
    }

    /// Set k, Apple Color Emoji's image side in ems, for a test of the
    /// strike choice at 1.25.
    #[cfg(test)]
    pub(crate) fn set_apple_side_em(&mut self, side_em: f32) {
        self.color.side_em = Some(side_em);
    }

    /// The bytes the image [`Self::ink_box`] draws a colour glyph into
    /// holds room for (tests).
    #[cfg(test)]
    pub(crate) fn image_room(&self) -> usize {
        self.image.0.data.capacity()
    }

    /// The box the glyph `key` names rasters into from its whole-pixel
    /// position, as `[left, top, right, bottom]` (x right, y down from the
    /// baseline, max exclusive; `left` and `top` may be negative): the
    /// placement [`Self::rasterize_key`] gives it, found from the outline
    /// it rasters (hinted unless its flag says not) without drawing it. A
    /// colour bitmap glyph's box (sbix, CBDT) is [`place`]'s, from its
    /// record and its PNG's header, with no decode; a COLR glyph is drawn
    /// to measure it, as the outline may not be what it draws.
    /// `None` when the glyph draws no pixel: a space, a raw CBDT bitmap
    /// with a side of 0, or a colour glyph that fails by its record or its
    /// box. A bitmap is not decoded here, so one that would fail to decode
    /// still has its box.
    ///
    /// `font` must be the face `key` names. A warm rasterizer allocates
    /// nothing for an unhinted outline glyph, a colour bitmap glyph some
    /// strike holds, or a hinted outline glyph whose face and size are
    /// among the 8 swash keeps hinting set up for; another hinted one sets
    /// one up (8 to 20 µs, allocating). A COLR glyph costs a draw.
    pub(crate) fn ink_box(&mut self, font: &RasterFont, key: GlyphKey) -> Option<[i32; 4]> {
        let key = key.cache_key(font.0.id());
        let class = self.color.class(font);
        if class == ColorClass::Bitmap {
            let face = self.color.face(font);
            let swash = font.as_swash();
            let size = f32::from_bits(key.font_size_bits);
            match self.color.find(face, &swash, key.glyph_id, size) {
                Some(Ok(found)) => {
                    let placed = found.placed(&swash, key.glyph_id, size);
                    return placed.ok().flatten().map(|(bounds, _)| bounds);
                }
                Some(Err(ColorFailed)) => return None,
                // No strike holds it: its outline, as it rasters.
                None => {}
            }
            let mut image = std::mem::take(&mut self.image);
            let ink = match self.rasterize(font, key, &mut image) {
                Ok(true) => box_of(image.0.placement),
                Ok(false) | Err(ColorFailed) => None,
            };
            give_back(&mut image.0.data);
            self.image = image;
            return ink;
        }
        let mut scaler = scaler_for(&mut self.context, font, &key);
        if class == ColorClass::Outline {
            // The box only: drawn, not straightened. The image drawn into
            // gives back what it holds past the kept size once the box is
            // read (a COLR glyph measured at a hero size would hold its
            // RGBA until the next colour glyph is measured).
            let ink = if render(&mut scaler, &key, &mut self.image) {
                box_of(self.image.0.placement)
            } else {
                None
            };
            give_back(&mut self.image.0.data);
            return ink;
        }
        outline_box(&mut scaler, &mut self.outline, &key)
    }

    /// The x-extent of the glyph `key` names, in pixels from its
    /// whole-pixel position, within the rows `[lo, hi]` pixels up from its
    /// baseline: its outline scaled unhinted (as CoreText draws it, so a
    /// hinted size cuts where native does; the pad covers the under-a-pixel
    /// a hinted edge moves), slanted and offset as it rasters, its edges
    /// flattened and each clipped to the rows. `None` when no edge enters
    /// them, and for every glyph of a face with any colour glyphs (colour
    /// outlines or bitmaps), its outline glyphs too: a face's colour cuts
    /// no underline, decided per face, not per glyph.
    ///
    /// `font` must be the face `key` names.
    pub(crate) fn band_extent(
        &mut self,
        font: &RasterFont,
        key: GlyphKey,
        lo: f32,
        hi: f32,
    ) -> Option<[f32; 2]> {
        let key = unhinted(key.cache_key(font.0.id()));
        let mut scaler = scaler_for(&mut self.context, font, &key);
        outline_band(&mut scaler, &mut self.outline, &key, lo, hi)
    }

    /// Whether `font` has outline glyphs alone, no colour ones: a face
    /// [`Self::box_run`] measures.
    pub(crate) fn outlines_alone(&mut self, font: &RasterFont) -> bool {
        self.color.class(font) == ColorClass::None
    }

    /// A run measuring boxes ([`Self::ink_box`]) through one scaler, set
    /// up for `key` (F-860): it serves every key that shares its face,
    /// size, weight and hinting ([`OutlineRun::serves`]), so the misses
    /// of a first paint set up one scaler for each face and size instead
    /// of one a glyph. `font` must be the face `key` names, with outline
    /// glyphs alone ([`Self::outlines_alone`]): [`Self::ink_box`] measures
    /// a face with colour glyphs a key at a time.
    #[inline(never)]
    pub(crate) fn box_run<'a>(&'a mut self, font: &'a RasterFont, key: GlyphKey) -> OutlineRun<'a> {
        #[cfg(debug_assertions)]
        {
            let alone = self.outlines_alone(font);
            debug_assert!(alone, "a face of outlines alone");
        }
        let id = font.0.id();
        OutlineRun {
            scaler: scaler_for(&mut self.context, font, &key.cache_key(id)),
            outline: &mut self.outline,
            id,
            lead: key,
            hinted: true,
        }
    }

    /// A run measuring band extents ([`Self::band_extent`]) through one
    /// scaler, set up for `key` unhinted: it serves every key that shares
    /// its face, size and weight, hinted or not. A face with colour glyphs
    /// has no extents, as [`Self::band_extent`] gives it none.
    #[inline(never)]
    pub(crate) fn band_run<'a>(
        &'a mut self,
        font: &'a RasterFont,
        key: GlyphKey,
    ) -> OutlineRun<'a> {
        let id = font.0.id();
        OutlineRun {
            scaler: scaler_for(&mut self.context, font, &unhinted(key.cache_key(id))),
            outline: &mut self.outline,
            id,
            lead: key,
            hinted: false,
        }
    }

    /// Scale the outline of each glyph `keys` name, unhinted, into the
    /// outline [`Self::band_extent`] and [`Self::ink_box`] scale into, and
    /// keep nothing: its buffers grow to the largest now, not at a later
    /// measure. A glyph's subpixel bin and slant do not change how many
    /// points and verbs its outline has, nor, unhinted, does its size for
    /// a TrueType outline. A CFF outline drops a line whose ends round to
    /// one 1/64 px point, so it can have fewer at a smaller size: scale it
    /// at a size no later measure exceeds. A hinted measure
    /// ([`Self::ink_box`] below 1.5x, up to 24 px) can differ by a point
    /// or two where the face's hinting flips a point on or off the curve.
    /// Returns how many it scaled: none for a face with colour glyphs,
    /// whose glyphs [`Self::band_extent`] never scales, or with no outline
    /// tables, and not a glyph the face does not hold.
    ///
    /// The keys share one scaler, set up from the first: the face's cache
    /// entry, its table parses and its variation coordinates once, not
    /// once a glyph. Each outline is the one a scaler of its own scales,
    /// to the bit: scaling one keeps nothing in the scaler. So the keys
    /// must name one face, size and weight (a numeric table's characters
    /// at one size); their glyphs and subpixel bins may differ.
    ///
    /// `font` must be the face the keys name.
    pub(crate) fn warm_outlines(
        &mut self,
        font: &RasterFont,
        keys: impl IntoIterator<Item = GlyphKey>,
    ) -> u32 {
        let mut keys = keys.into_iter();
        let Some(first) = keys.next() else {
            return 0;
        };
        let mut key = first.cache_key(font.0.id());
        key.flags.insert(CacheKeyFlags::DISABLE_HINTING);
        let mut scaler = scaler_for(&mut self.context, font, &key);
        if scaler.has_color_outlines() || scaler.has_color_bitmaps() || !scaler.has_outlines() {
            return 0;
        }
        let mut count = u32::from(scaler.scale_outline_into(key.glyph_id, &mut self.outline));
        for next in keys {
            debug_assert!(
                next.face_index() == first.face_index()
                    && next.font_size().to_bits() == first.font_size().to_bits()
                    && next.weight() == first.weight(),
                "the keys share one scaler: {next:?} against {first:?}"
            );
            count += u32::from(scaler.scale_outline_into(next.glyph_id(), &mut self.outline));
        }
        count
    }

    /// Rasterize the glyph `key` names from `font` into `out`, as
    /// cosmic-text's `SwashCache::get_image_uncached` does over a
    /// handed-over face. Returns `false`, leaving `out` empty, when the
    /// face has no image for the glyph. A glyph that draws nothing (a
    /// space) may still return `true`, with an image of no width or no
    /// height. The image's top-left corner is at the
    /// glyph's whole-pixel position ([`crate::GlyphRun::located`]) plus
    /// [`RasterImage::offset`].
    ///
    /// `font` must be the face `key` names ([`crate::RasterFaces::font`]),
    /// or the pixels are another face's glyph.
    ///
    /// # Errors
    ///
    /// [`ColorFailed`] for a colour glyph KUI cannot draw.
    pub(crate) fn rasterize_key(
        &mut self,
        font: &RasterFont,
        key: GlyphKey,
        out: &mut RasterImage,
    ) -> Result<bool, ColorFailed> {
        self.rasterize(font, key.cache_key(font.0.id()), out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use cosmic_text::{FontSystem, SubpixelBin, SwashCache};

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::{FontLibrary, TextEngine, TextOverflow, TextStyle};

    /// Tuffy (the default, with no italic face), IBM Plex Sans and its
    /// italic.
    fn three_faces() -> FontLibrary {
        bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build()
    }

    #[test]
    fn handles_are_send_and_sync() {
        fn send_sync<T: Send + Sync>() {}
        fn send<T: Send>() {}
        send_sync::<RasterFont>();
        send::<GlyphRasterizer>();
        send::<crate::RasterFaces>();
    }

    /// F-305's rule at its cases and on both edges: hinted below 1.5x up
    /// to 24 device px, unhinted from 1.5x at any size and past 24 px at
    /// any scale.
    #[test]
    fn hinting_follows_the_scale_and_the_device_size() {
        let (hinted, unhinted) = (CacheKeyFlags::empty(), CacheKeyFlags::DISABLE_HINTING);
        for (scale, size, flags) in [
            (1.0, 13.0, hinted),
            (2.0, 26.0, unhinted),
            (1.0, 32.0, unhinted),
            (1.0, 24.0, hinted),
            (1.0, 24.0_f32.next_up(), unhinted),
            (2.0, 16.0, unhinted),
            (1.25, 16.25, hinted),
            (1.5_f32.next_down(), 15.0, hinted),
            (1.5, 15.0, unhinted),
        ] {
            assert_eq!(hinting(scale, size), flags, "{size} px at {scale}x");
        }
    }

    /// Glyph cache keys from real shapes: three faces, sizes from 9 to 31
    /// px, every subpixel bin, synthesized italic (Tuffy has no italic
    /// face) and unhinted glyphs.
    fn cache_keys(library: &FontLibrary, wanted: usize) -> Vec<CacheKey> {
        let text = "TEMP 123.45 Wg@&%";
        let mut fonts = library.font_system();
        let mut keys = Vec::new();
        for size in 9..32 {
            let base = TextStyle::default().font_size(size as f32);
            for style in [
                base,
                base.italic(),
                base.font_family("IBM Plex Sans"),
                base.font_family("IBM Plex Sans").italic(),
            ] {
                let buffer = crate::TextBuffer::new(&mut fonts, text, &style, None);
                for run in buffer.buffer().layout_runs() {
                    for (index, glyph) in run.glyphs.iter().enumerate() {
                        let x = index as f32 * 0.3;
                        let mut key = glyph.physical((x, run.line_y), 1.0).cache_key;
                        if index % 5 == 0 {
                            key.flags |= CacheKeyFlags::DISABLE_HINTING;
                        }
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                }
                if keys.len() >= wanted {
                    keys.truncate(wanted);
                    return keys;
                }
            }
        }
        keys
    }

    #[test]
    fn the_rasterizer_matches_cosmic() {
        let library = three_faces();
        let keys = cache_keys(&library, 200);
        assert_eq!(keys.len(), 200);
        assert!(
            keys.iter()
                .any(|key| key.flags.contains(CacheKeyFlags::FAKE_ITALIC)),
            "anchor: some keys synthesize italic"
        );
        let faces: Vec<_> = keys.iter().map(FaceKey::of).collect();
        assert!(
            faces.iter().any(|face| *face != faces[0]),
            "anchor: more than one face"
        );

        let mut faces = library.raster_faces();
        let (table, tag) = library.face_table();
        let glyph_key = |key: &CacheKey| {
            GlyphKey::of(tag, table.index_of(key.font_id).expect("in the table"), key)
        };
        let mut reference_system =
            FontSystem::new_with_locale_and_db("en-US".into(), library.db.clone());
        let mut reference = SwashCache::new();
        let mut rasterizer = GlyphRasterizer::new();
        // One image for every key, so a byte an earlier glyph left behind
        // would show.
        let mut out = RasterImage::new();
        let mut drawn = 0;
        for key in keys {
            let font = faces.font(glyph_key(&key)).expect("the face opens");
            let ours = rasterizer
                .rasterize(font, key, &mut out)
                .expect("no colour face");
            let theirs = reference.get_image_uncached(&mut reference_system, key);
            assert_eq!(ours, theirs.is_some(), "{key:?}");
            let Some(theirs) = theirs else {
                continue;
            };
            drawn += 1;
            assert_eq!(out.0.content, theirs.content, "{key:?}");
            let (a, b) = (out.0.placement, theirs.placement);
            assert_eq!(
                (a.left, a.top, a.width, a.height),
                (b.left, b.top, b.width, b.height),
                "{key:?}"
            );
            assert!(out.0.data == theirs.data, "{key:?}: pixels differ");
        }
        assert!(drawn > 150, "anchor: most keys draw ({drawn})");
    }

    /// A glyph key holds all of its cache key: the face by its table
    /// index, which the table maps back to its id.
    #[test]
    fn a_glyph_key_holds_its_cache_key() {
        let library = three_faces();
        let keys = cache_keys(&library, 200);
        assert_eq!(keys.len(), 200);
        let (table, tag) = library.face_table();
        let mut held: Vec<GlyphKey> = Vec::new();
        for key in &keys {
            let index = table.index_of(key.font_id).expect("in the table");
            let glyph = GlyphKey::of(tag, index, key);
            assert_eq!(table.id_of(glyph.face_index()), Some(key.font_id));
            assert_eq!(glyph.cache_key(key.font_id), *key);
            assert_eq!(GlyphKey::from_bits(glyph.to_bits()), Some(glyph));
            assert_eq!(glyph.library_tag(), library.library_tag());
            assert_eq!(glyph.glyph_id(), key.glyph_id);
            assert_eq!(glyph.font_size().to_bits(), key.font_size_bits);
            assert!(!held.contains(&glyph), "distinct keys stay distinct");
            held.push(glyph);
        }
    }

    /// The raster faces open each face a key names and draw what the
    /// rasterizer draws from the cache key.
    #[test]
    fn raster_faces_draw_what_rasterize_draws() {
        let library = three_faces();
        let keys = cache_keys(&library, 200);
        let mut faces = library.raster_faces();
        let (table, tag) = library.face_table();
        let (mut ours, mut theirs) = (GlyphRasterizer::new(), GlyphRasterizer::new());
        let (mut a, mut b) = (RasterImage::new(), RasterImage::new());
        let mut drawn = 0;
        for key in keys {
            let glyph = GlyphKey::of(tag, table.index_of(key.font_id).unwrap(), &key);
            let drew = faces
                .rasterize(glyph, &mut ours, &mut a)
                .expect("the face opens");
            let font = faces.font(glyph).expect("the face is open");
            assert_eq!(Ok(drew), theirs.rasterize(font, key, &mut b), "{key:?}");
            drawn += usize::from(drew);
            let (p, q) = (a.0.placement, b.0.placement);
            assert_eq!(
                (p.left, p.top, p.width, p.height, a.0.content),
                (q.left, q.top, q.width, q.height, b.0.content),
                "{key:?}"
            );
            assert!(a.0.data == b.0.data, "{key:?}: pixels differ");
        }
        assert!(drawn > 150, "anchor: most keys draw ({drawn})");
    }

    #[test]
    fn locate_is_the_line_origin_position_of_the_shape_alone() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();
        let tag = library.library_tag();
        let (mut glyphs, mut binned, mut flipped, mut above) = (0, 0, 0, 0);
        for scale in [1.0, 1.5, 2.0] {
            for size in [9.0, 13.0, 17.5, 24.0] {
                let base = TextStyle::default().font_size(size);
                for style in [
                    base,
                    base.italic(),
                    base.font_family("IBM Plex Sans").letter_spacing(0.27),
                    base.font_family("IBM Plex Sans").italic(),
                ] {
                    let width = (90.0 * scale) as u32;
                    let shaped = engine
                        .shape_style("TEMP 123.45 Wg@&% one two", &style, Some(width), scale)
                        .clone();
                    let mut scaled = style;
                    scaled.font_size *= scale;
                    scaled.shape.letter_spacing *= scale;
                    let buffer = crate::TextBuffer::with_flags(
                        &mut fonts,
                        "TEMP 123.45 Wg@&% one two",
                        &scaled,
                        Some(width as f32),
                        hinting(scale, scaled.font_size),
                    );
                    for (run, cosmic_run) in shaped
                        .glyph_runs()
                        .iter()
                        .zip(buffer.buffer().layout_runs())
                    {
                        let count = crate::buffer_cache::cluster_count(cosmic_run.glyphs);
                        let spacing = buffer.letter_spacing();
                        for ((glyph, (key, [x, y])), (cluster, cosmic)) in run
                            .glyphs()
                            .iter()
                            .zip(run.located())
                            .zip(crate::buffer_cache::cluster_indices(cosmic_run.glyphs))
                        {
                            let visual = if cosmic_run.rtl {
                                count - 1 - cluster
                            } else {
                                cluster
                            };
                            let mut tracked = cosmic.clone();
                            tracked.x += spacing * visual as f32;
                            let font = fonts
                                .get_font(tracked.font_id, tracked.font_weight)
                                .expect("font opens");
                            tracked.font_weight =
                                DrawnWeight::of(font.as_swash(), tracked.font_id, fonts.db())
                                    .at(tracked.font_weight);
                            let at = tracked.physical((0.0, run.line_y()), 1.0);
                            let of = |cache: &CacheKey| GlyphKey::of(tag, glyph.face(), cache);
                            assert_eq!((key, [x, y]), (of(&at.cache_key), [at.x, at.y]));
                            let bin = at.cache_key.x_bin.as_float();
                            assert_eq!(bin, key.x_bin() as f32 * 0.25);
                            // Paint draws the glyph at `located`'s position
                            // plus a whole-pixel origin, with `located`'s key.
                            // cosmic-text resolving it at that origin instead
                            // gives the same glyph within a subpixel bin and
                            // a pixel row: f32 rounding of the origin can
                            // change the bin, and above the origin (y < 0)
                            // its truncation toward zero moves the row.
                            for (dx, dy) in [(1, 0), (7, 3), (64, 40), (1000, 250), (-20, -40)] {
                                let moved =
                                    tracked.physical((dx as f32, run.line_y() + dy as f32), 1.0);
                                let mut same = moved.cache_key;
                                same.x_bin = at.cache_key.x_bin;
                                assert_eq!(of(&same), key, "moved by ({dx}, {dy})");
                                assert!(
                                    (moved.y - (y + dy)).abs() <= 1,
                                    "y {} against {}",
                                    moved.y,
                                    y + dy
                                );
                                if dy < 0 {
                                    above += usize::from(moved.y != y + dy);
                                } else {
                                    flipped += usize::from(moved.y != y + dy);
                                }
                                let there = moved.x as f32 + moved.cache_key.x_bin.as_float();
                                let here = (x + dx) as f32 + bin;
                                assert!((there - here).abs() <= 0.25, "{there} against {here}");
                                flipped += usize::from(moved.cache_key.x_bin != at.cache_key.x_bin);
                            }
                            glyphs += 1;
                            binned += usize::from(bin != 0.0);
                        }
                    }
                }
            }
        }
        assert!(glyphs > 1000, "anchor: {glyphs} glyphs");
        assert!(
            binned * 2 > glyphs,
            "anchor: most glyphs sit between pixels ({binned} of {glyphs})"
        );
        // 26 of 4,392 resolutions at the four positive origins changed bin
        // or row when this was written.
        let resolutions = glyphs * 5;
        assert!(
            flipped * 20 < resolutions,
            "{flipped} bin or row changes in {resolutions} resolutions at a moved origin"
        );
        assert!(above > 0, "anchor: the origin above moves some rows");
    }

    #[test]
    fn located_pairs_each_glyph_with_the_baseline_of_its_run() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();
        let style = TextStyle::default().font_size(16.0);
        let shaped = engine
            .shape_style("one two three four five six", &style, Some(40), 1.0)
            .clone();
        let buffer = crate::TextBuffer::with_flags(
            &mut fonts,
            "one two three four five six",
            &style,
            Some(40.0),
            hinting(1.0, style.font_size),
        );
        let runs = shaped.glyph_runs();
        assert!(runs.len() >= 3, "anchor: it wraps ({} lines)", runs.len());
        let mut last_row = None;
        for (run, cosmic_run) in runs.iter().zip(buffer.buffer().layout_runs()) {
            assert_eq!(run.located().len(), run.glyphs().len(), "one per glyph");
            let located: Vec<_> = run.located().collect();
            let each: Vec<_> = run
                .glyphs()
                .iter()
                .zip(cosmic_run.glyphs.iter())
                .map(|(glyph, cosmic)| {
                    let mut cosmic = cosmic.clone();
                    let font = fonts
                        .get_font(cosmic.font_id, cosmic.font_weight)
                        .expect("font opens");
                    cosmic.font_weight =
                        DrawnWeight::of(font.as_swash(), cosmic.font_id, fonts.db())
                            .at(cosmic.font_weight);
                    let phys = cosmic.physical((0.0, run.line_y()), 1.0);
                    (
                        GlyphKey::of(run.tag, glyph.face(), &phys.cache_key),
                        [phys.x, phys.y],
                    )
                })
                .collect();
            assert_eq!(located, each, "at the run's baseline");
            let row = located.first().expect("a glyph on every line").1[1];
            assert_eq!(row, run.baseline());
            if let Some(last) = last_row {
                assert!(
                    row >= last + 10,
                    "each run on its own row: {row} after {last}"
                );
            }
            last_row = Some(row);
        }
    }

    #[test]
    fn only_the_lines_up_to_max_lines_are_displayed() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let text = "one two three four five six seven eight";
        let capped = TextStyle::default()
            .font_size(16.0)
            .max_lines(2)
            .overflow(TextOverflow::Visible);
        let shaped = engine.shape_style(text, &capped, Some(40), 1.0).clone();
        assert!(
            shaped.glyph_runs().len() > 2,
            "anchor: it wraps past two lines"
        );
        let shown = shaped.displayed_runs();
        assert_eq!(shown.len(), 2);
        assert_eq!(Some(shown[1].line_y()), shaped.last_baseline());
        let all = engine
            .shape_style(text, &capped.max_lines(0), Some(40), 1.0)
            .clone();
        assert_eq!(
            all.displayed_runs().len(),
            all.glyph_runs().len(),
            "control: uncapped"
        );
        let empty = engine.shape_style("", &capped, None, 1.0).clone();
        assert!(empty.displayed_runs().len() <= 1);
        assert!(
            empty
                .displayed_runs()
                .iter()
                .all(|run| run.glyphs().is_empty())
        );
        let single = TextStyle::default().font_size(16.0).single_line();
        let lines = engine.shape_style("one\ntwo", &single, None, 1.0).clone();
        assert_eq!(
            lines.displayed_runs().len(),
            1,
            "a single line over a newline"
        );
        let two = engine
            .shape_style("one\ntwo", &capped.max_lines(0), None, 1.0)
            .clone();
        assert_eq!(
            two.displayed_runs().len(),
            2,
            "control: a newline is a line"
        );
        let ellipsis = capped.overflow(TextOverflow::Ellipsis);
        let cut = engine.shape_style(text, &ellipsis, Some(40), 1.0).clone();
        assert_eq!(cut.displayed_runs().len(), 2, "an ellipsis at two lines");
        let rtl = engine
            .shape_style(
                "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} \u{5d8}\u{5d5}\u{5d1}",
                &capped,
                Some(30),
                1.0,
            )
            .clone();
        assert!(
            rtl.glyph_runs().len() > 2,
            "anchor: the Hebrew wraps past two lines"
        );
        assert_eq!(rtl.displayed_runs().len(), 2, "right to left");
        let flat = engine
            .shape_style(text, &capped.line_height(0.2), Some(40), 1.0)
            .clone();
        assert_eq!(
            flat.displayed_runs().len(),
            2,
            "lines closer than their text"
        );
    }

    /// Every bit of `outline`: its layers, points and verbs.
    fn outline_bytes(outline: &Outline) -> Vec<u8> {
        let mut bytes = vec![u8::from(outline.is_color())];
        for count in [outline.len(), outline.points().len(), outline.verbs().len()] {
            bytes.extend(u32::try_from(count).expect("small").to_le_bytes());
        }
        for point in outline.points() {
            bytes.extend(point.x.to_bits().to_le_bytes());
            bytes.extend(point.y.to_bits().to_le_bytes());
        }
        bytes.extend(outline.verbs().iter().map(|verb| *verb as u8));
        bytes
    }

    /// The outline `key` names, scaled unhinted through a scaler of its
    /// own, as the outline warm-up scaled each glyph before its glyphs
    /// shared one: `None` where that scaled none.
    fn scaled_alone(
        rasterizer: &mut GlyphRasterizer,
        font: &RasterFont,
        key: GlyphKey,
    ) -> Option<Vec<u8>> {
        let mut key = key.cache_key(font.0.id());
        key.flags.insert(CacheKeyFlags::DISABLE_HINTING);
        let mut scaler = scaler_for(&mut rasterizer.context, font, &key);
        (!scaler.has_color_outlines()
            && !scaler.has_color_bitmaps()
            && scaler.has_outlines()
            && scaler.scale_outline_into(key.glyph_id, &mut rasterizer.outline))
        .then(|| outline_bytes(&rasterizer.outline))
    }

    /// A numeric table's 19 characters, scaled through one scaler as its
    /// landing's outline warm-up scales them (IBM Plex Sans, at the
    /// warm-up's 1024 px), are each the outline a scaler of its own
    /// scales, to the bit, the last of any number scaled before it; and
    /// one scaler is set up for all of them, not one a character.
    /// Control: the 19 outlines differ from one another, and a character
    /// at another size differs, so the comparison sees a glyph or a size
    /// changed.
    #[test]
    fn a_numeric_table_s_characters_share_one_scaler_to_the_bit() {
        const SIZE: f32 = 1024.0;
        let library = bundled()
            .font_data(PLEX)
            .font_data(TUFFY)
            .default_family("IBM Plex Sans")
            .build();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(13.0)
            .numeric()
            .max_lines(1);
        engine.prewarm(&[crate::FontSpec::of(&style)]);
        let id = engine.style(&style);
        // The load-proof wait (F-419, F-510): no wall-clock bound.
        let table = crate::numeric::table::wait_for_worker(
            &library,
            || {
                engine.drain_numeric();
                engine.numeric(id).copied()
            },
            "no numeric table landed",
        );
        let mut placed = [crate::GlyphPlace::default()];
        let mut key_at = |byte: u8, size: f32| {
            table.place(&[byte], size, &mut placed)?;
            Some(table.locate(&placed[0], size, 1.0, 0.0).0)
        };
        let keys: Vec<GlyphKey> = crate::numeric::ALPHABET
            .into_iter()
            .filter_map(|byte| key_at(byte, SIZE))
            .collect();
        assert_eq!(keys.len(), 19, "anchor: the table accepts all 19");
        let mut faces = library.raster_faces();
        let font = faces.font(keys[0]).expect("the face opens");
        let mut alone = GlyphRasterizer::new();
        let outlines: Vec<Vec<u8>> = (keys.iter())
            .map(|&key| scaled_alone(&mut alone, font, key).expect("each has an outline"))
            .collect();

        let mut shared = GlyphRasterizer::new();
        for (at, key) in keys.iter().enumerate() {
            let before = scalers_built();
            let scaled = shared.warm_outlines(font, keys[..=at].iter().copied());
            assert_eq!(
                (scaled, scalers_built() - before),
                (u32::try_from(at + 1).expect("small"), 1),
                "each scaled, through one scaler"
            );
            assert!(
                outline_bytes(&shared.outline) == outlines[at],
                "{:?} (glyph {}), after {at} others through the same scaler",
                char::from(crate::numeric::ALPHABET[at]),
                key.glyph_id()
            );
        }

        let distinct: std::collections::HashSet<&Vec<u8>> = outlines.iter().collect();
        assert_eq!(distinct.len(), 19, "control: no two outlines alike");
        let eight = key_at(b'8', SIZE / 2.0).expect("an 8");
        let half = scaled_alone(&mut alone, font, eight).expect("an outline");
        assert!(half != outlines[8], "control: another size differs");
    }

    /// The outline warm-up sets up no scaler for no keys; past a glyph
    /// its face does not hold, it scales the keys after it; and it scales
    /// nothing of a face with colour glyphs, its outline glyphs included.
    #[test]
    fn the_warm_up_scales_what_its_face_holds_and_nothing_in_colour() {
        let located = |library: &FontLibrary, text: &str| {
            let mut engine = TextEngine::new(library);
            let shaped = engine
                .shape_style(text, &TextStyle::default().font_size(13.0), None, 1.0)
                .clone();
            let keys: Vec<GlyphKey> = shaped.glyph_runs()[0]
                .located()
                .map(|(key, _)| key)
                .collect();
            let font = engine.font_of(keys[0]).expect("the face").clone();
            (keys, font)
        };
        let mut rasterizer = GlyphRasterizer::new();
        let (keys, font) = located(&three_faces(), "A8");
        assert_eq!(keys.len(), 2, "anchor: one face");
        let before = scalers_built();
        assert_eq!(rasterizer.warm_outlines(&font, []), 0);
        assert_eq!(scalers_built(), before, "no keys, no scaler");
        let mut lacked = keys[0].cache_key(font.0.id());
        lacked.glyph_id = u16::MAX;
        let lacked = GlyphKey::of(keys[0].library_tag(), keys[0].face_index(), &lacked);
        assert_eq!(rasterizer.warm_outlines(&font, [lacked]), 0, "anchor");
        assert_eq!(
            rasterizer.warm_outlines(&font, [lacked, keys[0], keys[1]]),
            2,
            "the keys after a glyph the face lacks"
        );
        assert!(
            Some(outline_bytes(&rasterizer.outline))
                == scaled_alone(&mut GlyphRasterizer::new(), &font, keys[1]),
            "the last to the bit"
        );
        let colour = bundled()
            .font_data(super::color_tests::tuffy_with_colr())
            .default_family("Tuffy")
            .build();
        let (keys, font) = located(&colour, "AB");
        assert_eq!(keys.len(), 2, "anchor: one face");
        assert_eq!(rasterizer.warm_outlines(&font, keys), 0, "colour");
    }

    /// The displayed keys of `text` in `style` at `scale`, in order.
    pub(crate) fn keys_of(
        engine: &mut TextEngine,
        text: &str,
        style: &TextStyle,
        scale: f32,
    ) -> Vec<GlyphKey> {
        let shaped = engine.shape_style(text, style, None, scale).clone();
        (shaped.displayed_runs().iter())
            .flat_map(|run| run.located().map(|(key, _)| key))
            .collect()
    }

    /// `keys` with hinting set as `hinted` says.
    pub(crate) fn hinted(keys: &[GlyphKey], hinted: bool) -> Vec<GlyphKey> {
        (keys.iter())
            .map(|key| {
                let mut flags = key.flags();
                flags.set(CacheKeyFlags::DISABLE_HINTING, !hinted);
                key.with_flags(flags)
            })
            .collect()
    }

    /// Rows to cut glyphs at: below, across and above the baseline.
    pub(crate) const ROWS: [(f32, f32); 3] = [(-4.0, -1.0), (-1.5, 2.5), (2.0, 6.0)];

    /// The keys F-860's run tests measure, as runs: IBM Plex Sans 13 px
    /// `gjpq`, Tuffy 13 px `Wy@`, IBM Plex Sans 13 px `A` (a run of one
    /// between two other faces and sizes), IBM Plex Sans 9 px `AǺg` hinted,
    /// the same unhinted (hinting moves `Ǻ`'s box by pixels at 9 px), and
    /// Tuffy 13 px `%` (a run of one). The engine holds their faces.
    pub(crate) fn run_segments(engine: &mut TextEngine) -> [Vec<GlyphKey>; 6] {
        let plex = TextStyle::default().font_family("IBM Plex Sans");
        let tuffy = TextStyle::default();
        let plex_13 = keys_of(engine, "gjpq", &plex.font_size(13.0), 1.0);
        let tuffy_13 = keys_of(engine, "Wy@", &tuffy.font_size(13.0), 1.0);
        let one = keys_of(engine, "A", &plex.font_size(13.0), 1.0);
        let plex_9 = keys_of(engine, "AǺg", &plex.font_size(9.0), 1.0);
        let last = keys_of(engine, "%", &tuffy.font_size(13.0), 1.0);
        assert_eq!(
            (
                plex_13.len(),
                tuffy_13.len(),
                one.len(),
                plex_9.len(),
                last.len()
            ),
            (4, 3, 1, 3, 1),
            "anchor: a key a character"
        );
        [
            hinted(&plex_13, true),
            hinted(&tuffy_13, true),
            hinted(&one, true),
            hinted(&plex_9, true),
            hinted(&plex_9, false),
            hinted(&last, true),
        ]
    }

    /// An outline run (F-860) measures each key it serves as the key's
    /// own scaler would, to the bit: boxes hinted as their keys say, band
    /// extents unhinted, through the one scaler it set up. A box run
    /// serves keys of its face, size, weight and hinting; a band run
    /// serves both hintings. The fixtures hold no variable face, so a
    /// weight is checked only as a key the run does not serve.
    #[test]
    fn an_outline_run_measures_each_key_it_serves_as_alone() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let segments = run_segments(&mut engine);
        let mut alone = GlyphRasterizer::new();
        let mut runs = GlyphRasterizer::new();
        let bits = |extent: Option<[f32; 2]>| extent.map(|[x0, x1]| [x0.to_bits(), x1.to_bits()]);
        let (mut boxed, mut cut) = (0, 0);
        for keys in &segments {
            let font = engine.font_of(keys[0]).expect("its face").clone();
            assert!(runs.outlines_alone(&font), "anchor: outlines alone");
            // Each key alone first: those set up scalers of their own.
            // Every key is cut at every row.
            let asked: Vec<(GlyphKey, f32, f32)> = (keys.iter())
                .flat_map(|&key| ROWS.iter().map(move |&(lo, hi)| (key, lo, hi)))
                .collect();
            let want_boxes: Vec<_> = keys.iter().map(|&key| alone.ink_box(&font, key)).collect();
            let want_extents: Vec<_> = (asked.iter())
                .map(|&(key, lo, hi)| bits(alone.band_extent(&font, key, lo, hi)))
                .collect();
            let before = scalers_built();
            let mut run = runs.box_run(&font, keys[0]);
            for (&key, want) in keys.iter().zip(&want_boxes) {
                assert!(run.serves(key), "{key:?}");
                let ours = run.ink_box(key);
                assert_eq!(ours, *want, "{key:?}");
                boxed += usize::from(ours.is_some());
            }
            assert_eq!(scalers_built() - before, 1, "one scaler a box run");
            let before = scalers_built();
            let mut run = runs.band_run(&font, keys[0]);
            for (&(key, lo, hi), want) in asked.iter().zip(&want_extents) {
                let ours = run.band_extent(key, lo, hi);
                assert_eq!(bits(ours), *want, "{key:?} at {lo}..{hi}");
                cut += usize::from(ours.is_some());
            }
            assert_eq!(scalers_built() - before, 1, "one scaler a band run");
        }
        assert!(
            boxed > 10 && cut > 3,
            "anchor: {boxed} boxes, {cut} extents"
        );

        let [plex_13, tuffy_13, _, plex_9, plain_9, _] = &segments;
        let font = engine.font_of(plex_9[0]).expect("its face").clone();
        let hinted_9: Vec<_> = plex_9
            .iter()
            .map(|&key| alone.ink_box(&font, key))
            .collect();
        let unhinted_9: Vec<_> = plain_9
            .iter()
            .map(|&key| alone.ink_box(&font, key))
            .collect();
        assert_ne!(hinted_9, unhinted_9, "anchor: hinting moves a 9 px box");
        // And an extent the band runs above measure (each key at each
        // row): a band run set up hinted would measure it moved.
        let hinted_extent = |key: GlyphKey, lo: f32, hi: f32| {
            let mut fresh = GlyphRasterizer::new();
            let key = key.cache_key(font.0.id());
            let mut scaler = scaler_for(&mut fresh.context, &font, &key);
            bits(outline_band(&mut scaler, &mut fresh.outline, &key, lo, hi))
        };
        let moved = (plex_9.iter()).any(|&key| {
            (ROWS.iter()).any(|&(lo, hi)| {
                hinted_extent(key, lo, hi) != bits(alone.band_extent(&font, key, lo, hi))
            })
        });
        assert!(
            moved,
            "anchor: hinting moves a 9 px extent the run measures"
        );
        let heavier = {
            let mut key = plex_13[1].cache_key(font.0.id());
            key.font_weight = fontdb::Weight(plex_13[1].weight() + 300);
            GlyphKey::of(plex_13[1].library_tag(), plex_13[1].face_index(), &key)
        };
        assert_ne!(
            heavier.weight(),
            plex_13[1].weight(),
            "anchor: another weight"
        );
        let run = runs.box_run(&font, plex_13[0]);
        let serves: Vec<bool> = [tuffy_13[0], plex_9[0], hinted(plex_13, false)[1], heavier]
            .into_iter()
            .map(|key| run.serves(key))
            .collect();
        assert_eq!(serves, [false; 4], "a font, a size, hinting, a weight");
        let run = runs.band_run(&font, plex_9[0]);
        assert!(run.serves(plain_9[1]), "a band run serves both hintings");
        assert!(
            !run.serves(plex_13[0]) && !run.serves(tuffy_13[0]),
            "a size, a font"
        );
    }

    /// A run measures each key at the key's own subpixel bin and slant,
    /// never its lead's (F-860): IBM Plex Sans 13 px `gjpq` at each x bin,
    /// upright and slanted, through one box run and one band run, each
    /// equal to the key measured alone.
    #[test]
    fn a_run_measures_each_key_at_its_own_bin_and_slant() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let segments = run_segments(&mut engine);
        let mut alone = GlyphRasterizer::new();
        let mut runs = GlyphRasterizer::new();
        let bits = |extent: Option<[f32; 2]>| extent.map(|[x0, x1]| [x0.to_bits(), x1.to_bits()]);
        let font = engine.font_of(segments[0][0]).expect("its face").clone();
        let id = font.0.id();
        let mut variants = Vec::new();
        for &key in &segments[0] {
            for x_bin in [
                SubpixelBin::Zero,
                SubpixelBin::One,
                SubpixelBin::Two,
                SubpixelBin::Three,
            ] {
                for slanted in [false, true] {
                    let mut cache = key.cache_key(id);
                    cache.x_bin = x_bin;
                    cache.flags.set(CacheKeyFlags::FAKE_ITALIC, slanted);
                    variants.push(GlyphKey::of(key.library_tag(), key.face_index(), &cache));
                }
            }
        }
        let (lo, hi) = ROWS[2];
        let variant_boxes: Vec<_> = (variants.iter())
            .map(|&key| alone.ink_box(&font, key))
            .collect();
        let variant_extents: Vec<_> = (variants.iter())
            .map(|&key| bits(alone.band_extent(&font, key, lo, hi)))
            .collect();
        // Each key's eight: bins 0 to 3, each upright then slanted.
        assert!(
            (variant_boxes.chunks(8)).any(|of| of[0] != of[2] || of[0] != of[4] || of[0] != of[6]),
            "anchor: a bin moves a box"
        );
        assert!(
            (variant_boxes.chunks(8)).any(|of| of[0] != of[1]),
            "anchor: the slant moves a box"
        );
        assert!(
            (variant_extents.chunks(8)).any(|of| of[0] != of[1] && of[0].is_some()),
            "anchor: the slant moves an extent"
        );
        let before = scalers_built();
        let mut run = runs.box_run(&font, variants[0]);
        for (&key, want) in variants.iter().zip(&variant_boxes) {
            assert!(run.serves(key), "{key:?}");
            assert_eq!(run.ink_box(key), *want, "{key:?}");
        }
        let mut run = runs.band_run(&font, variants[0]);
        for (&key, want) in variants.iter().zip(&variant_extents) {
            assert!(run.serves(key), "{key:?}");
            assert_eq!(bits(run.band_extent(key, lo, hi)), *want, "{key:?}");
        }
        assert_eq!(scalers_built() - before, 2, "a scaler a run");
    }

    /// A face with colour glyphs is not measured in box runs
    /// ([`GlyphRasterizer::ink_box`] measures it a key at a time). A band
    /// run over it gives no extent, as each key alone gives none. The face
    /// here has COLR glyphs; a bitmap face (CBDT, sbix) takes the same
    /// branch, by its colour class.
    #[test]
    fn a_colour_face_takes_no_box_run_and_cuts_nothing() {
        let colour = bundled()
            .font_data(super::color_tests::tuffy_with_colr())
            .default_family("Tuffy")
            .build();
        let mut engine = TextEngine::new(&colour);
        let keys = keys_of(
            &mut engine,
            "AB",
            &TextStyle::default().font_size(13.0),
            1.0,
        );
        assert_eq!(keys.len(), 2, "anchor: one face");
        let font = engine.font_of(keys[0]).expect("its face").clone();
        let mut rasterizer = GlyphRasterizer::new();
        assert!(!rasterizer.outlines_alone(&font));
        let before = scalers_built();
        let mut run = rasterizer.band_run(&font, keys[0]);
        let extents: Vec<_> = keys
            .iter()
            .map(|&key| run.band_extent(key, -4.0, 6.0))
            .collect();
        assert_eq!((scalers_built() - before, extents), (1, vec![None; 2]));
    }
}

#[cfg(test)]
mod cbdt_corpus;
#[cfg(test)]
mod color_corpus;
#[cfg(test)]
mod color_fuzz;
#[cfg(test)]
pub(crate) mod color_tests;
