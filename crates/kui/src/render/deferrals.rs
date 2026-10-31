//! Render work a renderer deferred in one frame (FW2'), on its way to the
//! render thread.

use crate::layout::Rect;

/// What one frame's renderer deferred (FW2').
///
/// Work that fits a later frame leaves its region in the window's damage
/// when the frame is submitted, and the render thread wakes the window
/// with `WakeReason::DEFERRED` for it. Work whose estimate alone exceeds
/// the render-stage budget r(T) never fits: re-arming it would produce a
/// frame per slot that defers it again (map FW-6), so it is only counted
/// (`WakeSlot::deferrals_suppressed`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct RenderDeferrals {
    /// The bounding rect of the fitting work's regions, in logical window
    /// coordinates, as the damage is. Coarse, and free of allocation.
    region: Option<Rect>,
    fitting: u32,
    never_fits: u32,
}

impl RenderDeferrals {
    /// Note one piece of deferred work that would draw `region`.
    ///
    /// Fitting work whose region the window's damage cannot hold re-arms
    /// nothing: it is neither counted nor added to the region. The damage
    /// drops such a region, so re-arming it would cost a frame that draws
    /// nothing, and a union with it would widen the region of the other
    /// work, or make it one the damage drops too.
    pub(crate) fn defer(&mut self, region: Rect, never_fits: bool) {
        if never_fits {
            self.never_fits = self.never_fits.saturating_add(1);
        } else if damage_can_hold(region) {
            self.fitting = self.fitting.saturating_add(1);
            self.region = Some(self.region.map_or(region, |held| held.union(&region)));
        }
    }

    /// The region the next frame must draw again: the fitting work's.
    pub(crate) const fn rearm_region(&self) -> Option<Rect> {
        self.region
    }

    /// Pieces of deferred work that fit a later frame.
    pub(crate) const fn fitting(&self) -> u32 {
        self.fitting
    }

    /// Pieces of deferred work whose estimate alone exceeds r(T).
    pub(crate) const fn never_fits(&self) -> u32 {
        self.never_fits
    }

    /// Whether nothing was deferred.
    #[cfg(test)]
    pub(crate) const fn is_empty(&self) -> bool {
        self.fitting == 0 && self.never_fits == 0
    }
}

/// Whether the window's damage can hold `region`: a finite extent with
/// area, the rects `DamageRegion::mark_rect` keeps.
fn damage_can_hold(region: Rect) -> bool {
    region.left().is_finite()
        && region.top().is_finite()
        && region.width().is_finite()
        && region.height().is_finite()
        && region.width() > 0.0
        && region.height() > 0.0
}

#[cfg(test)]
mod tests {
    use super::RenderDeferrals;
    use crate::layout::Rect;

    #[test]
    fn nothing_deferred_is_empty() {
        let deferrals = RenderDeferrals::default();
        assert!(deferrals.is_empty());
        assert_eq!(deferrals.rearm_region(), None);
        assert_eq!((deferrals.fitting(), deferrals.never_fits()), (0, 0));
    }

    #[test]
    fn fitting_work_unions_its_regions() {
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), false);
        deferrals.defer(Rect::from_xywh(20.0, 5.0, 10.0, 10.0), false);
        assert_eq!(deferrals.fitting(), 2);
        assert_eq!(
            deferrals.rearm_region(),
            Some(Rect::from_xywh(0.0, 0.0, 30.0, 15.0))
        );
        assert!(!deferrals.is_empty());
    }

    #[test]
    fn work_that_never_fits_is_counted_and_marks_no_region() {
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), true);
        assert_eq!((deferrals.fitting(), deferrals.never_fits()), (0, 1));
        assert_eq!(deferrals.rearm_region(), None);
        assert!(!deferrals.is_empty());
        deferrals.defer(Rect::from_xywh(50.0, 50.0, 4.0, 4.0), false);
        assert_eq!(
            deferrals.rearm_region(),
            Some(Rect::from_xywh(50.0, 50.0, 4.0, 4.0)),
            "only the fitting work's region is re-marked"
        );
    }

    /// Fitting work whose region the window's damage cannot hold (no area,
    /// or an extent that is not finite) re-arms nothing, and leaves the
    /// region of the other fitting work as it is.
    #[test]
    fn a_region_the_damage_cannot_hold_rearms_nothing() {
        let held = Rect::from_xywh(10.0, 10.0, 20.0, 20.0);
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(held, false);
        // Each fails one condition the damage puts on a rect.
        for region in [
            Rect::from_xywh(0.0, 0.0, 0.0, 10.0),
            Rect::from_xywh(0.0, 0.0, 10.0, 0.0),
            Rect::from_xywh(5.0, 5.0, -3.0, 4.0),
            Rect::from_xywh(f32::NAN, 0.0, 10.0, 10.0),
            Rect::from_xywh(0.0, f32::NEG_INFINITY, 10.0, 10.0),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 10.0),
            Rect::from_xywh(0.0, 0.0, 10.0, f32::INFINITY),
        ] {
            deferrals.defer(region, false);
        }
        assert_eq!(deferrals.fitting(), 1);
        assert_eq!(deferrals.rearm_region(), Some(held));
    }

    /// Alone, such work defers nothing: no region, no count, so the render
    /// thread signals no frame that would draw nothing.
    #[test]
    fn work_that_would_draw_nothing_defers_nothing() {
        let mut deferrals = RenderDeferrals::default();
        deferrals.defer(Rect::from_xywh(40.0, 40.0, 0.0, 10.0), false);
        assert_eq!(deferrals.fitting(), 0);
        assert_eq!(deferrals.rearm_region(), None);
        assert!(deferrals.is_empty());
    }
}
