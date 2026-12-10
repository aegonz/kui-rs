// SPDX-License-Identifier: MIT OR Apache-2.0

use harfrust::Shaper;
use linebender_resource_handle::{Blob, FontData};
use skrifa::raw::{ReadError, TableProvider as _};
use skrifa::{metrics::Metrics, prelude::*};
// re-export skrifa
pub use skrifa;
// re-export peniko::Font;
#[cfg(feature = "peniko")]
pub use linebender_resource_handle::FontData as PenikoFont;

use core::fmt;

use alloc::sync::Arc;
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;
use fontdb::Style;
use self_cell::self_cell;

pub mod fallback;
pub use fallback::{Fallback, PlatformFallback};

pub use self::system::*;
mod system;

struct OwnedFaceData {
    data: Arc<dyn AsRef<[u8]> + Send + Sync>,
    shaper_data: harfrust::ShaperData,
    shaper_instance: harfrust::ShaperInstance,
    metrics: Metrics,
}

self_cell!(
    struct OwnedFace {
        owner: OwnedFaceData,

        #[covariant]
        dependent: Shaper,
    }
);

struct FontMonospaceFallback {
    monospace_em_width: Option<f32>,
    scripts: Vec<[u8; 4]>,
    unicode_codepoints: Vec<u32>,
}

/// A font
pub struct Font {
    #[cfg(feature = "swash")]
    swash: (u32, swash::CacheKey),
    harfrust: OwnedFace,
    data: FontData,
    id: fontdb::ID,
    monospace_fallback: Option<FontMonospaceFallback>,
    pub(crate) italic_or_oblique: bool,
}

impl fmt::Debug for Font {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Font")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Font {
    pub const fn id(&self) -> fontdb::ID {
        self.id
    }

    pub fn monospace_em_width(&self) -> Option<f32> {
        self.monospace_fallback
            .as_ref()
            .and_then(|x| x.monospace_em_width)
    }

    pub fn scripts(&self) -> &[[u8; 4]] {
        self.monospace_fallback.as_ref().map_or(&[], |x| &x.scripts)
    }

    pub fn unicode_codepoints(&self) -> &[u32] {
        self.monospace_fallback
            .as_ref()
            .map_or(&[], |x| &x.unicode_codepoints)
    }

    pub fn data(&self) -> &[u8] {
        self.data.data.data()
    }

    pub fn shaper(&self) -> &harfrust::Shaper<'_> {
        self.harfrust.borrow_dependent()
    }

    pub(crate) fn shaper_instance(&self) -> &harfrust::ShaperInstance {
        &self.harfrust.borrow_owner().shaper_instance
    }

    pub fn metrics(&self) -> &Metrics {
        &self.harfrust.borrow_owner().metrics
    }

    #[cfg(feature = "peniko")]
    pub fn as_peniko(&self) -> PenikoFont {
        self.data.clone()
    }

    #[cfg(feature = "swash")]
    pub fn as_swash(&self) -> swash::FontRef<'_> {
        let swash = &self.swash;
        swash::FontRef {
            data: self.data(),
            offset: swash.0,
            key: swash.1,
        }
    }

    /// KUI patch (`vendor/cosmic-text/KUI-PATCH.md`, F-740): the face's glyph advances at the
    /// instance its shaper uses, for Basic shaping.
    #[cfg(feature = "swash")]
    pub(crate) fn advances(&self) -> Advances<'_> {
        let coords = self.shaper().coords();
        let font = FontRef::from_index(self.data(), self.data.index).ok();
        let h_metrics = (font.as_ref())
            .and_then(|font| font.hmtx().ok())
            .map_or(&[][..], |hmtx| hmtx.h_metrics());
        // At the default instance (every coordinate 0) harfrust reads no delta either.
        let hvar = font
            .filter(|_| coords.iter().any(|coord| coord.to_bits() != 0))
            .and_then(|font| font.hvar().ok())
            .map(|hvar| (hvar, coords));
        Advances {
            h_metrics,
            hvar,
            upem: self.metrics().units_per_em,
        }
    }
}

/// KUI patch (`vendor/cosmic-text/KUI-PATCH.md`, F-740): a face's glyph advances at the instance
/// its shaper uses (the `wght` location the face was opened at, clamped to its axis), read as
/// harfrust reads them for Advanced shaping, through read-fonts: the `hmtx` advance (the last
/// long metric's past the table's end; half the em in a face with no `hmtx`), plus at any
/// instance but the default one the `HVAR` delta, which read-fonts computes in whole units. A
/// face that varies its advances through `gvar` alone (no `HVAR`) keeps its default ones here;
/// harfrust reads those from `gvar`'s phantom points.
#[cfg(feature = "swash")]
pub(crate) struct Advances<'a> {
    h_metrics: &'a [skrifa::raw::tables::hmtx::LongMetric],
    hvar: Option<(
        skrifa::raw::tables::hvar::Hvar<'a>,
        &'a [skrifa::instance::NormalizedCoord],
    )>,
    upem: u16,
}

#[cfg(feature = "swash")]
impl Advances<'_> {
    /// `glyph`'s advance in font units.
    pub(crate) fn units(&self, glyph: u16) -> i32 {
        let mut advance = (self.h_metrics.get(usize::from(glyph)))
            .or_else(|| self.h_metrics.last())
            .map_or(i32::from(self.upem) / 2, |metric| {
                i32::from(metric.advance())
            });
        if let Some((hvar, coords)) = &self.hvar {
            advance += hvar
                .advance_width_delta(GlyphId::new(u32::from(glyph)), coords)
                .unwrap_or_default()
                .to_i32();
        }
        advance
    }

    /// The advance `width` gives, in font units.
    pub(crate) fn width(&self, width: Width) -> i32 {
        match width {
            Width::Of(glyph) => self.units(glyph),
            Width::HalfOf(glyph) => self.units(glyph) / 2,
            Width::Units(units) => units,
        }
    }

    /// `units` in ems, as Advanced shaping divides harfrust's advances.
    pub(crate) fn ems(&self, units: i32) -> f32 {
        units as f32 / f32::from(self.upem)
    }
}

/// KUI patch (`vendor/cosmic-text/KUI-PATCH.md`, F-740): the advance Basic shaping gives a glyph,
/// before reading any advance, so a face the walk tries reads its tables only when it has a
/// character the walk looks for.
#[cfg(feature = "swash")]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Width {
    /// The advance of this glyph.
    Of(u16),
    /// Half the advance of this glyph, rounded toward zero.
    HalfOf(u16),
    /// This many font units.
    Units(i32),
}

/// KUI patch (`vendor/cosmic-text/KUI-PATCH.md`, F-740): what harfrust's normalizer draws for `c`
/// when a face (its `charmap`, `upem` units per em) lacks it, without a walk: the glyph and its
/// advance. A space character (its `space_fallback` set) takes the face's space glyph at
/// harfrust's width for it (`_hb_ot_shape_fallback_spaces`), except that EN QUAD and EM QUAD take
/// EN SPACE's and EM SPACE's glyph first, their canonical decompositions; U+2011 takes U+2010's
/// glyph. `None` for any other character, or when the face lacks the stand-in too (then the
/// character walks, as under Advanced shaping).
#[cfg(feature = "swash")]
pub(crate) fn stand_in(c: char, charmap: &swash::Charmap<'_>, upem: u16) -> Option<(u16, Width)> {
    let mapped = |c: char| Some(charmap.map(c)).filter(|&glyph| glyph != 0);
    let own = |glyph: u16| (glyph, Width::Of(glyph));
    match c {
        '\u{2011}' => return mapped('\u{2010}').map(own),
        '\u{2000}' | '\u{2001}' => {
            let decomposed = if c == '\u{2000}' {
                '\u{2002}'
            } else {
                '\u{2003}'
            };
            if let Some(glyph) = mapped(decomposed) {
                return Some(own(glyph));
            }
        }
        _ => (),
    }
    // harfrust's `space_fallback` widths, as `_hb_ot_shape_fallback_spaces` sets them: none
    // leaves the space glyph's own.
    let upem = i32::from(upem);
    let em = |n: i32| Some(Width::Units((upem + n / 2) / n));
    let width = match c {
        '\u{00A0}' | '\u{202F}' => None,
        '\u{2000}' | '\u{2002}' => em(2),
        '\u{2001}' | '\u{2003}' | '\u{3000}' => em(1),
        '\u{2004}' => em(3),
        '\u{2005}' => em(4),
        '\u{2006}' => em(6),
        '\u{2009}' => em(5),
        '\u{200A}' => em(16),
        '\u{205F}' => Some(Width::Units(upem * 4 / 18)),
        '\u{2007}' => ('0'..='9').find_map(mapped).map(Width::Of),
        '\u{2008}' => (mapped('.').or_else(|| mapped(','))).map(Width::Of),
        _ => return None,
    };
    let space = mapped(' ')?;
    let width = match c {
        '\u{202F}' => Width::HalfOf(space),
        _ => width.unwrap_or(Width::Of(space)),
    };
    Some((space, width))
}

impl Font {
    pub fn new(db: &fontdb::Database, id: fontdb::ID, weight: fontdb::Weight) -> Option<Self> {
        let info = db.face(id)?;

        let data = match &info.source {
            fontdb::Source::Binary(data) => Arc::clone(data),
            #[cfg(feature = "std")]
            fontdb::Source::File(path) => {
                log::warn!("Unsupported fontdb Source::File('{}')", path.display());
                return None;
            }
            #[cfg(feature = "std")]
            fontdb::Source::SharedFile(_path, data) => Arc::clone(data),
        };

        // It's a bit unfortunate but we need to parse the data into a `FontRef`
        // twice--once to construct the HarfRust `ShaperInstance` and
        // `ShaperData`, and once to create the persistent `FontRef` tied to the
        // lifetime of the face data.
        let font_ref = FontRef::from_index((*data).as_ref(), info.index).ok()?;
        let location = font_ref
            .axes()
            .location([(Tag::new(b"wght"), weight.0 as f32)]);
        let metrics = font_ref.metrics(Size::unscaled(), &location);

        let monospace_fallback = if cfg!(feature = "monospace_fallback") {
            (|| {
                let glyph_metrics = font_ref.glyph_metrics(Size::unscaled(), &location);
                let charmap = font_ref.charmap();
                let monospace_em_width = info
                    .monospaced
                    .then(|| {
                        let hor_advance = glyph_metrics.advance_width(charmap.map(' ')?)?;
                        let upem = metrics.units_per_em;
                        Some(hor_advance / f32::from(upem))
                    })
                    .flatten();

                if info.monospaced && monospace_em_width.is_none() {
                    None?;
                }

                let scripts = font_ref
                    .gpos()
                    .ok()?
                    .script_list()
                    .ok()?
                    .script_records()
                    .iter()
                    .chain(
                        font_ref
                            .gsub()
                            .ok()?
                            .script_list()
                            .ok()?
                            .script_records()
                            .iter(),
                    )
                    .map(|script| script.script_tag().into_bytes())
                    .collect();

                let mut unicode_codepoints = Vec::new();

                for (code_point, _) in charmap.mappings() {
                    unicode_codepoints.push(code_point);
                }

                unicode_codepoints.shrink_to_fit();

                Some(FontMonospaceFallback {
                    monospace_em_width,
                    scripts,
                    unicode_codepoints,
                })
            })()
        } else {
            None
        };

        let (shaper_instance, shaper_data) = {
            (
                harfrust::ShaperInstance::from_coords(&font_ref, location.coords().iter().copied()),
                harfrust::ShaperData::new(&font_ref),
            )
        };

        Some(Self {
            id: info.id,
            monospace_fallback,
            #[cfg(feature = "swash")]
            swash: {
                let swash = swash::FontRef::from_index((*data).as_ref(), info.index as usize)?;
                (swash.offset, swash.key)
            },
            harfrust: OwnedFace::try_new(
                OwnedFaceData {
                    data: Arc::clone(&data),
                    shaper_data,
                    shaper_instance,
                    metrics,
                },
                |OwnedFaceData {
                     data,
                     shaper_data,
                     shaper_instance,
                     ..
                 }| {
                    let font_ref = FontRef::from_index((**data).as_ref(), info.index)?;
                    let shaper = shaper_data
                        .shaper(&font_ref)
                        .instance(Some(shaper_instance))
                        .build();
                    Ok::<_, ReadError>(shaper)
                },
            )
            .ok()?,
            data: FontData::new(Blob::new(data), info.index),
            italic_or_oblique: info.style == Style::Italic || info.style == Style::Oblique,
        })
    }
}

#[cfg(test)]
mod test {
    #[test]
    fn test_fonts_load_time() {
        use crate::FontSystem;
        use sys_locale::get_locale;

        #[cfg(not(target_arch = "wasm32"))]
        let now = std::time::Instant::now();

        let mut db = fontdb::Database::new();
        let locale = get_locale().expect("Local available");
        db.load_system_fonts();
        FontSystem::new_with_locale_and_db(locale, db);

        #[cfg(not(target_arch = "wasm32"))]
        println!("Fonts load time {}ms.", now.elapsed().as_millis());
    }
}
