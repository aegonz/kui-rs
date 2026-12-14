//! Icon tables: each [`IconSet`] of a font library as glyph ids and ink
//! boxes, so an icon is placed by reading a table, with no shaping.
//!
//! The library build loads each set's faces ([`load`]), checks them and
//! measures every icon's outline in every weight ([`Icons::new`]): cold,
//! once per library. A paint then asks [`FontLibrary::icon`] for an icon at
//! a size in device pixels and gets its glyph key, where its pen goes and
//! the box its ink stays inside.
//!
//! The faces are for rasters only. They are in the library's face table,
//! so a raster thread opens them as it opens any face, and out of the
//! database text is shaped from, so no character ever falls back to an
//! icon.
//!
//! [`FontLibrary::icon`]: crate::FontLibrary::icon

use std::fmt;
use std::sync::Arc;

use kui_types::icon::{IconId, IconSet, IconWeight};
use read_fonts::tables::{head::Head, hhea::Hhea};
use read_fonts::{FontData, FontRead};

use crate::face_table::FaceTable;
use crate::glyph_key::{GlyphKey, NO_FACE};
use crate::raster::{GlyphRasterizer, RasterFont};

/// The weights, in the order of [`IconSet::faces`].
const WEIGHTS: [IconWeight; 3] = [IconWeight::Regular, IconWeight::Bold, IconWeight::Fill];

/// The tables that give a glyph colours or bitmaps of its own, where an
/// icon is drawn in one ink from its outline.
const COLOUR_TABLES: [&[u8; 4]; 5] = [b"COLR", b"sbix", b"CBDT", b"CBLC", b"SVG "];

/// The tables an outline is in, any one of them.
const OUTLINE_TABLES: [&[u8; 4]; 3] = [b"glyf", b"CFF ", b"CFF2"];

/// The table index of an id with no set.
const NO_SET: u8 = u8::MAX;

/// One icon at one size, in whole device pixels from the top-left corner
/// of its em square, x right and y down
/// ([`FontLibrary::icon`](crate::FontLibrary::icon)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconGlyph {
    /// What names its raster: coverage, unhinted, its baseline to the
    /// nearest quarter pixel. It is the icon's, the weight's and the em's
    /// alone, whatever pixel the icon is drawn at.
    pub key: GlyphKey,
    /// Where its glyph's origin goes: the left edge, and the first whole
    /// pixel at or below the baseline. The key's y bin raises the raster
    /// from there, so this is not the baseline itself.
    pub pen: [i32; 2],
    /// The box its raster stays inside, `[left, top, right, bottom]`, max
    /// exclusive: its outline's, rounded outward. It can reach past the em
    /// square, and has no width for an icon with no ink. A composite
    /// glyph's parts are rounded to 1/64 pixel apart, so its raster can
    /// pass the box by that much: pad it as text's box is padded.
    pub ink: [i32; 4],
}

/// The largest em an icon is drawn at, in device pixels: a raster of it is
/// a megabyte of coverage.
const MAX_EM_PX: u16 = 1_024;

/// The em of an icon `points` logical points tall at `scale`, in whole
/// device pixels from 1 to 1,024.
///
/// A size that is not positive and finite gives 0, which draws nothing
/// ([`FontLibrary::icon`](crate::FontLibrary::icon)). It is the one rule a
/// paint and the glyph prewarm
/// ([`DeclaredStyles::prewarm_icon`](crate::DeclaredStyles::prewarm_icon))
/// size icons by, so the prewarm's keys are the paint's.
#[inline]
#[must_use]
pub fn icon_em_px(points: f32, scale: f32) -> u16 {
    let size = points * scale;
    if size.is_finite() && size > 0.0 {
        (size.round() as u16).clamp(1, MAX_EM_PX)
    } else {
        0
    }
}

/// An icon's glyph in one face and its ink box in font units, y up:
/// `[x_min, y_min, x_max, y_max]`, all 0 with no ink.
#[derive(Debug, Clone, Copy, Default)]
struct Outline {
    glyph: u16,
    ink: [i16; 4],
}

/// An icon in one face of one library, at no size yet: the one place a key
/// is made, for a paint and for the glyph prewarm.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnsizedIcon {
    tag: u32,
    face: u16,
    glyph: u16,
    units_per_em: u16,
    ascent: i16,
}

impl UnsizedIcon {
    /// The baseline's distance below the em square's top with an em of
    /// `em_px` pixels, in quarter pixels, to the nearest.
    ///
    /// An ascent is seldom whole pixels (Phosphor's is 15/16 of the em:
    /// 22.5 pixels at 24). Rounded to a pixel, it would draw a centred icon
    /// up to half a pixel off centre, its top and bottom edges unalike.
    #[inline]
    fn baseline_quarters(self, em_px: u16) -> i64 {
        let upem = i64::from(self.units_per_em);
        (4 * i64::from(self.ascent) * i64::from(em_px) + upem / 2).div_euclid(upem)
    }

    /// Its key at an em of `em_px` pixels, and the row its origin goes at:
    /// the first whole pixel at or below the baseline, which the key's y
    /// bin raises the raster from.
    #[inline]
    pub(crate) fn at(self, em_px: u16) -> (GlyphKey, i32) {
        let quarters = self.baseline_quarters(em_px);
        let row = -(-quarters).div_euclid(4);
        let bin = (4 * row - quarters) as u32;
        let key = GlyphKey::outline(self.tag, self.face, self.glyph, em_px, bin);
        (key, row as i32)
    }
}

/// An icon's outlines by weight, aligned so a lookup reads one cache line.
#[derive(Debug, Clone, Copy, Default)]
#[repr(align(32))]
struct Icon([Outline; 3]);

const _: () = assert!(size_of::<Icon>() == 32);

/// One set's icons.
#[derive(Clone)]
struct IconTable {
    set: &'static IconSet,
    /// Each weight's index in the library's face table, or [`NO_FACE`].
    faces: [u16; 3],
    units_per_em: u16,
    ascent: i16,
    /// By icon index.
    icons: Box<[Icon]>,
}

/// A set whose faces are in a font database.
pub(crate) struct LoadedSet {
    set: &'static IconSet,
    faces: [Option<fontdb::ID>; 3],
}

impl LoadedSet {
    /// The set's faces.
    pub(crate) fn faces(&self) -> impl Iterator<Item = fontdb::ID> + use<> {
        self.faces.into_iter().flatten()
    }
}

/// Load each set's faces into `db`.
///
/// # Panics
///
/// When two sets share an id, or a set has no face or one whose data is not
/// a single font fontdb loads.
pub(crate) fn load(db: &mut fontdb::Database, sets: &[&'static IconSet]) -> Vec<LoadedSet> {
    for (at, set) in sets.iter().enumerate() {
        if let Some(other) = sets[..at].iter().find(|other| other.id == set.id) {
            panic!(
                "icon sets {:?} and {:?} share the id {:?}",
                other.name, set.name, set.id
            );
        }
        assert!(
            set.faces.iter().any(Option::is_some),
            "icon set {:?} has no face",
            set.name
        );
    }
    sets.iter()
        .map(|&set| LoadedSet {
            set,
            faces: WEIGHTS.map(|weight| {
                let data = set.face(weight)?;
                let ids = db.load_font_source(fontdb::Source::Binary(Arc::new(data)));
                match ids[..] {
                    [id] => Some(id),
                    // fontdb passes over a font it cannot read or name.
                    _ => refuse(
                        set,
                        weight,
                        format_args!(
                            "{} fonts with a family name and a PostScript name in the \
                             face's data, not one",
                            ids.len()
                        ),
                    ),
                }
            }),
        })
        .collect()
}

/// Stop the library build: `set` cannot draw its icons in `weight`.
#[cold]
fn refuse(set: &IconSet, weight: IconWeight, why: fmt::Arguments<'_>) -> ! {
    panic!("icon set {:?}, {weight:?}: {why}", set.name)
}

/// Every icon set of one font library.
#[derive(Clone)]
pub(crate) struct Icons {
    tables: Box<[IconTable]>,
    /// The index in `tables` of the set of each catalog id, or [`NO_SET`].
    of: [u8; 256],
    /// The sets' faces, which text is never shaped with.
    faces: Box<[fontdb::ID]>,
}

impl Icons {
    /// The tables of `loaded`, whose faces are in `db` and in `table`, the
    /// face table tagged `tag`.
    ///
    /// # Panics
    ///
    /// When a face cannot draw its set's icons
    /// ([`FontLibraryBuilder::build`](crate::FontLibraryBuilder::build)
    /// lists the cases), or past 255 sets.
    pub(crate) fn new(
        loaded: &[LoadedSet],
        db: &fontdb::Database,
        table: &FaceTable,
        tag: u32,
    ) -> Self {
        assert!(
            loaded.len() <= usize::from(NO_SET),
            "a font library holds at most {NO_SET} icon sets"
        );
        let mut rasterizer = GlyphRasterizer::new();
        let mut of = [NO_SET; 256];
        let tables = loaded
            .iter()
            .enumerate()
            .map(|(at, loaded)| {
                of[usize::from(loaded.set.id.get())] = at as u8;
                IconTable::new(loaded, db, table, tag, &mut rasterizer)
            })
            .collect();
        Self {
            tables,
            of,
            faces: loaded.iter().flat_map(LoadedSet::faces).collect(),
        }
    }

    /// The sets' faces.
    pub(crate) fn faces(&self) -> &[fontdb::ID] {
        &self.faces
    }

    /// The sets, in the order they were given.
    pub(crate) fn sets(&self) -> impl ExactSizeIterator<Item = &'static IconSet> + '_ {
        self.tables.iter().map(|table| table.set)
    }

    /// Icon `id` in `weight`, for the library tagged `tag`, and its ink in
    /// font units.
    #[inline]
    fn find(&self, tag: u32, id: IconId, weight: IconWeight) -> Option<(UnsizedIcon, [i16; 4])> {
        let at = self.of[usize::from(id.set.get())];
        let table = self.tables.get(usize::from(at))?;
        let face = table.faces[weight as usize];
        let Outline { glyph, ink } = table.icons.get(usize::from(id.index))?.0[weight as usize];
        let icon = UnsizedIcon {
            tag,
            face,
            glyph,
            units_per_em: table.units_per_em,
            ascent: table.ascent,
        };
        (face != NO_FACE).then_some((icon, ink))
    }

    /// [`Self::find`], without the ink: what a prewarm keeps until it has a
    /// scale.
    pub(crate) fn unsized_icon(
        &self,
        tag: u32,
        id: IconId,
        weight: IconWeight,
    ) -> Option<UnsizedIcon> {
        self.find(tag, id, weight).map(|(icon, _)| icon)
    }

    /// [`FontLibrary::icon`](crate::FontLibrary::icon), for the library
    /// tagged `tag`.
    #[inline]
    pub(crate) fn glyph(
        &self,
        tag: u32,
        id: IconId,
        weight: IconWeight,
        em_px: u16,
    ) -> Option<IconGlyph> {
        let (icon, [x_min, y_min, x_max, y_max]) = self.find(tag, id, weight)?;
        if !(1..=MAX_EM_PX).contains(&em_px) {
            return None;
        }
        let (key, row) = icon.at(em_px);
        // Font units to pixels right of the left edge and below the top, in
        // whole numbers (quarter pixels times the units per em), so no size
        // rounds a box the wrong way.
        let whole = 4 * i64::from(icon.units_per_em);
        let baseline = icon.baseline_quarters(em_px) * i64::from(icon.units_per_em);
        let scaled = |units: i16| 4 * i64::from(units) * i64::from(em_px);
        let floor = |at: i64| at.div_euclid(whole) as i32;
        let ceil = |at: i64| -((-at).div_euclid(whole) as i32);
        Some(IconGlyph {
            key,
            pen: [0, row],
            ink: [
                floor(scaled(x_min)),
                floor(baseline - scaled(y_max)),
                ceil(scaled(x_max)),
                ceil(baseline - scaled(y_min)),
            ],
        })
    }
}

impl fmt::Debug for Icons {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.tables.iter().map(|table| table.set))
            .finish()
    }
}

impl IconTable {
    /// The table of `loaded`, checked and measured with `rasterizer`.
    fn new(
        loaded: &LoadedSet,
        db: &fontdb::Database,
        table: &FaceTable,
        tag: u32,
        rasterizer: &mut GlyphRasterizer,
    ) -> Self {
        let set = loaded.set;
        let mut icons = vec![Icon::default(); set.codes.len()].into_boxed_slice();
        let mut faces = [NO_FACE; 3];
        let mut em: Option<(u16, i16)> = None;
        for weight in WEIGHTS {
            let Some(id) = loaded.faces[weight as usize] else {
                continue;
            };
            // The weight the keys carry ([`GlyphKey::outline`]).
            let font = cosmic_text::Font::new(db, id, fontdb::Weight::NORMAL)
                .map(|font| RasterFont(Arc::new(font)))
                .unwrap_or_else(|| refuse(set, weight, format_args!("the face does not open")));
            let this = checked_em(set, weight, &font);
            let of_the_set = *em.get_or_insert(this);
            let (upem, _) = of_the_set;
            if of_the_set != this {
                refuse(
                    set,
                    weight,
                    format_args!(
                        "{} units per em and an ascent of {}, not {} and {} as in the set's \
                         other faces",
                        this.0, this.1, of_the_set.0, of_the_set.1
                    ),
                );
            }
            let face = table
                .index_of(id)
                .expect("the face table holds every loaded face");
            faces[weight as usize] = face;
            let charmap = font.as_swash().charmap();
            // At one pixel a font unit, the box a raster would cover is the
            // box in font units, rounded outward. One scaler measures them
            // all.
            let at_upem = |glyph| GlyphKey::outline(tag, face, glyph, upem, 0);
            let mut run = rasterizer.box_run(&font, at_upem(0));
            for (index, (&code, icon)) in set.codes.iter().zip(&mut icons).enumerate() {
                let glyph = charmap.map(code);
                if glyph == 0 {
                    refuse(
                        set,
                        weight,
                        format_args!("no glyph for icon {index}, U+{code:04X}"),
                    );
                }
                let ink = run.ink_box(at_upem(glyph)).unwrap_or_else(|| {
                    // No box: a glyph with no contour, or one that did not
                    // scale, which would draw nothing with no word said.
                    if !run.scales(at_upem(glyph)) {
                        refuse(
                            set,
                            weight,
                            format_args!(
                                "the outline of icon {index}, U+{code:04X}, does not read"
                            ),
                        );
                    }
                    [0; 4]
                });
                let [left, top, right, bottom] = ink.map(|edge| {
                    i16::try_from(edge).unwrap_or_else(|_| {
                        refuse(
                            set,
                            weight,
                            format_args!("icon {index}, U+{code:04X}, reaches past 16-bit units"),
                        )
                    })
                });
                icon.0[weight as usize] = Outline {
                    glyph,
                    ink: [left, -bottom, right, -top],
                };
            }
        }
        let (units_per_em, ascent) = em.expect("`load` refused a set with no face");
        Self {
            set,
            faces,
            units_per_em,
            ascent,
            icons,
        }
    }
}

/// `font`'s units per em and ascent, once it is seen to hold outlines, no
/// colour, and an em that is its ascent less its descent.
fn checked_em(set: &IconSet, weight: IconWeight, font: &RasterFont) -> (u16, i16) {
    let face = font.as_swash();
    let table = |tag: &[u8; 4]| face.table(swash::tag_from_bytes(tag)).map(FontData::new);
    if let Some(tag) = COLOUR_TABLES.iter().find(|tag| table(tag).is_some()) {
        refuse(
            set,
            weight,
            format_args!(
                "the face has a colour table ({}): an icon is drawn in one ink",
                tag.escape_ascii()
            ),
        );
    }
    if !OUTLINE_TABLES.iter().any(|tag| table(tag).is_some()) {
        refuse(set, weight, format_args!("the face has no outlines"));
    }
    let head = table(b"head").and_then(|data| Head::read(data).ok());
    let hhea = table(b"hhea").and_then(|data| Hhea::read(data).ok());
    let (Some(head), Some(hhea)) = (head, hhea) else {
        refuse(
            set,
            weight,
            format_args!("the face has no head or hhea table"),
        );
    };
    let upem = head.units_per_em();
    let (ascent, descent) = (hhea.ascender().to_i16(), hhea.descender().to_i16());
    // The format's least, which also keeps a lookup's sums in an `i32`.
    if upem < 16 {
        refuse(set, weight, format_args!("{upem} units per em, under 16"));
    }
    if i32::from(ascent) - i32::from(descent) != i32::from(upem) {
        refuse(
            set,
            weight,
            format_args!(
                "hhea's ascent of {ascent} and descent of {descent} do not make the em of {upem}"
            ),
        );
    }
    (upem, ascent)
}

#[cfg(test)]
mod tests;
