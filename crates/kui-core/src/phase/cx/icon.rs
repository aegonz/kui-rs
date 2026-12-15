//! Paint's icon verb: one icon as one glyph, placed from the font
//! library's icon tables with no shaping.

use kui_text::{IconGlyph, icon_em_px};
use kui_types::Align2;
use kui_types::icon::{IconId, IconWeight};

use super::{AA_PAD_PX, GlyphRec, Paint, PaintCx, Run, SNAP_PAD_PX, anchor_origin_px, flags};

impl PaintCx<'_> {
    /// Draw icon `id` in `weight`, its em `px` points tall, in `paint`: its
    /// em square centred in `rect` (`[x0, y0, x1, y1]`, local points), and
    /// moved to whole device pixels as text is. The em is whole device
    /// pixels too, so an icon is as sharp at any place and has one raster
    /// for each size and weight.
    ///
    /// It shapes nothing and allocates nothing: it reads the icon's glyph
    /// from a table ([`kui_text::FontLibrary::icon`]) and draws it with
    /// text's glyphs. Ink can pass the em square, and `rect` cuts nothing.
    ///
    /// Returns whether the window has the icon. It draws nothing and says
    /// `false` when the set lacks the icon or the weight, so a caller can
    /// draw another, and when `px` is no size: 0, negative or not finite.
    /// A window whose font library lacks the whole set
    /// ([`kui_text::FontLibraryBuilder::icon_sets`]), or that has no text
    /// engine, is a mistake in its set-up: a release build draws nothing
    /// and counts it ([`Phases::textless_paints`](super::super::Phases::textless_paints)).
    /// A node that is not measured ([`Self::measured`]) draws nothing and
    /// says `false`.
    ///
    /// # Panics
    ///
    /// In a debug build when `rect` is not finite, the window has no text
    /// engine, or its font library lacks the set.
    pub fn icon(
        &mut self,
        rect: [f32; 4],
        id: IconId,
        weight: IconWeight,
        px: f32,
        paint: Paint,
    ) -> bool {
        if !self.measured() {
            return false;
        }
        debug_assert!(
            rect.iter().all(|at| at.is_finite()),
            "{:?} drew an icon in {rect:?}: coordinates must be finite",
            self.node
        );
        let (scale, row) = (self.scale, self.row);
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return false;
        };
        let em = icon_em_px(px, scale);
        let Some(IconGlyph { key, pen, ink }) = wt.fonts.icon(id, weight, em) else {
            if !wt.fonts.icon_sets().any(|set| set.id == id.set) {
                self.note_no_icon_set(id);
            }
            return false;
        };
        if ink[0] >= ink[2] {
            return true;
        }
        let slot = if self.recheck {
            wt.slots.lookup_readonly(key)
        } else {
            wt.slots.slot(key)
        };
        let centre = [(rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5];
        let corner = anchor_origin_px(
            self.base,
            centre,
            [f32::from(em); 2],
            Align2::CENTER_CENTER,
            scale,
        );
        let at = |x: i32, y: i32| {
            [
                (corner[0] + x) as f32 / scale,
                (corner[1] + y) as f32 / scale,
            ]
        };
        let ([x0, y0], [x1, y1]) = (at(ink[0], ink[1]), at(ink[2], ink[3]));
        let glyph =
            GlyphRec::new(at(pen[0], pen[1]), slot, paint, row).with_common_flags(flags::SNAP);
        // An icon's face has outlines alone: the plain glyph pipeline.
        self.scratch.push_glyph_run(
            row,
            [x0, y0, x1, y1],
            AA_PAD_PX + SNAP_PAD_PX,
            1,
            std::iter::once(glyph),
            Run::SLIM,
        );
        true
    }

    #[cold]
    fn note_no_icon_set(&mut self, id: IconId) {
        debug_assert!(
            false,
            "{:?} drew {id:?}, whose set the window's font library lacks \
             (FontLibraryBuilder::icon_sets)",
            self.node
        );
        if !self.recheck {
            self.scratch.textless += 1;
        }
    }
}
