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
    pub(crate) fn defer(&mut self, region: Rect, never_fits: bool) {
        if never_fits {
            self.never_fits = self.never_fits.saturating_add(1);
        } else {
            self.fitting = self.fitting.saturating_add(1);
            self.region = Some(self.region.map_or(region, |held| held.union(&region)));
        }
    }

    /// The region the next frame must draw again: the fitting work's.
    pub(crate) const fn rearm_region(&self) -> Option<Rect> {
        self.region
    }

    /// Pieces of deferred work that fit a later frame.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "only tests read the counts until the render thread takes them"
        )
    )]
    pub(crate) const fn fitting(&self) -> u32 {
        self.fitting
    }

    /// Pieces of deferred work whose estimate alone exceeds r(T).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "only tests read the counts until the render thread takes them"
        )
    )]
    pub(crate) const fn never_fits(&self) -> u32 {
        self.never_fits
    }

    /// Whether nothing was deferred.
    #[cfg(test)]
    pub(crate) const fn is_empty(&self) -> bool {
        self.fitting == 0 && self.never_fits == 0
    }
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
}
