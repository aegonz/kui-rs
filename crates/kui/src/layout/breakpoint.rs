//! Named breakpoints inspired by Bootstrap 5.3.
//!
//! Six breakpoints define minimum-width thresholds. A width "matches" a
//! breakpoint when it is at least the breakpoint's `min_px`. The matched
//! breakpoint at a given width is the largest one whose threshold is
//! satisfied — e.g. at width 1000 px, `LG` matches (`min_px` 992), so does
//! `MD` (768), `SM` (576), and `XS` (0); `XL` (1200) does not.
//!
//! This module is the building block of the responsive layout system; UI
//! code typically does not match on `Breakpoint` directly. Instead, use
//! [`ResponsiveValue`] to declare per-breakpoint values:
//!
//! ```
//! use kui::layout::{Breakpoint, ResponsiveValue};
//!
//! let padding = ResponsiveValue::new(8.0)
//!     .at(Breakpoint::MD, 16.0)
//!     .at(Breakpoint::LG, 24.0);
//!
//! assert_eq!(padding.resolve(500.0), 8.0); // XS bucket
//! assert_eq!(padding.resolve(800.0), 16.0); // MD bucket
//! assert_eq!(padding.resolve(1300.0), 24.0); // LG bucket (XL has no override)
//! ```
//!
//! # Why Bootstrap 5.3
//!
//! Bootstrap 5.3 thresholds (0 / 576 / 768 / 992 / 1200 / 1400 px) are the
//! most widely-recognized named breakpoints among UI/UX designers and
//! frontend developers. Adopting them means kui apps interoperate
//! vocabulary-wise with the broader web-design ecosystem. Apps that prefer
//! different thresholds (Tailwind, desktop-tuned scales) can layer their
//! own scale on top — the breakpoint values are publicly accessible via
//! [`Breakpoint::min_px`].

use std::cmp::Ordering;

/// Named viewport-width breakpoints with Bootstrap 5.3 thresholds.
///
/// Listed in ascending order of minimum width:
///
/// | Breakpoint | min-width |
/// |------------|-----------|
/// | [`Self::XS`]  |    0 px |
/// | [`Self::SM`]  |  576 px |
/// | [`Self::MD`]  |  768 px |
/// | [`Self::LG`]  |  992 px |
/// | [`Self::XL`]  | 1200 px |
/// | [`Self::XXL`] | 1400 px |
///
/// See [Bootstrap 5.3 layout/breakpoints](https://getbootstrap.com/docs/5.3/layout/breakpoints/).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Breakpoint {
    /// Extra-small viewports (`>= 0 px`). The default fallback bucket.
    #[default]
    XS,
    /// Small viewports (`>= 576 px`).
    SM,
    /// Medium viewports (`>= 768 px`).
    MD,
    /// Large viewports (`>= 992 px`).
    LG,
    /// Extra-large viewports (`>= 1200 px`).
    XL,
    /// Extra-extra-large viewports (`>= 1400 px`).
    XXL,
}

impl Breakpoint {
    /// Lowest-to-highest list, useful for iterating during resolution.
    pub const ALL: [Breakpoint; 6] = [Self::XS, Self::SM, Self::MD, Self::LG, Self::XL, Self::XXL];

    /// Minimum width in points at which this breakpoint matches.
    #[inline]
    #[must_use]
    pub const fn min_px(self) -> f32 {
        match self {
            Self::XS => 0.0,
            Self::SM => 576.0,
            Self::MD => 768.0,
            Self::LG => 992.0,
            Self::XL => 1200.0,
            Self::XXL => 1400.0,
        }
    }

    /// Largest breakpoint whose `min_px` is `<= width`. Returns `XS` for
    /// any non-negative width.
    #[must_use]
    pub fn matching(width: f32) -> Self {
        let mut best = Self::XS;
        for bp in Self::ALL {
            if width >= bp.min_px() {
                best = bp;
            }
        }
        best
    }

    /// True iff `self` matches a given width — equivalent to
    /// `width >= self.min_px()`.
    #[inline]
    #[must_use]
    pub fn matches(self, width: f32) -> bool {
        width >= self.min_px()
    }

    /// Ordinal value for total ordering (`XS = 0`, `XXL = 5`).
    #[inline]
    #[must_use]
    pub const fn ordinal(self) -> u8 {
        match self {
            Self::XS => 0,
            Self::SM => 1,
            Self::MD => 2,
            Self::LG => 3,
            Self::XL => 4,
            Self::XXL => 5,
        }
    }
}

impl PartialOrd for Breakpoint {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Breakpoint {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.ordinal().cmp(&other.ordinal())
    }
}

/// A value that varies by [`Breakpoint`].
///
/// Construct with [`Self::new`] for the base value (`XS` bucket), then
/// chain [`Self::at`] to override at any specific breakpoint. Resolution
/// walks from `XXL` down to `XS` and returns the first stored override
/// whose breakpoint matches the input width — i.e. the value declared at
/// the highest active breakpoint wins.
#[derive(Debug, Clone)]
pub struct ResponsiveValue<T> {
    base: T,
    overrides: [Option<T>; 6],
}

impl<T: Clone> ResponsiveValue<T> {
    /// Create a responsive value with `base` as the default for any width
    /// (effectively the `XS` bucket — overridable via [`Self::at`]).
    #[inline]
    pub fn new(base: T) -> Self {
        Self {
            base,
            overrides: Default::default(),
        }
    }

    /// Declare an override at the given breakpoint. Multiple calls to the
    /// same breakpoint replace the prior override; calls to different
    /// breakpoints accumulate.
    #[inline]
    #[must_use]
    pub fn at(mut self, breakpoint: Breakpoint, value: T) -> Self {
        self.overrides[breakpoint.ordinal() as usize] = Some(value);
        self
    }

    /// Resolve to a concrete value for the given width.
    ///
    /// Walks from `XXL` down; returns the first override whose breakpoint
    /// matches `width`. Falls back to `base` if no override applies.
    #[must_use]
    pub fn resolve(&self, width: f32) -> T {
        for bp in Breakpoint::ALL.iter().rev() {
            if bp.matches(width)
                && let Some(value) = &self.overrides[bp.ordinal() as usize]
            {
                return value.clone();
            }
        }
        self.base.clone()
    }

    /// Borrow the value that would be returned by [`Self::resolve`] without
    /// cloning.
    #[must_use]
    pub fn get(&self, width: f32) -> &T {
        for bp in Breakpoint::ALL.iter().rev() {
            if bp.matches(width)
                && let Some(value) = &self.overrides[bp.ordinal() as usize]
            {
                return value;
            }
        }
        &self.base
    }
}

impl<T: Default + Clone> Default for ResponsiveValue<T> {
    #[inline]
    fn default() -> Self {
        Self::new(T::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_min_px_matches_bootstrap_53() {
        assert_eq!(Breakpoint::XS.min_px(), 0.0);
        assert_eq!(Breakpoint::SM.min_px(), 576.0);
        assert_eq!(Breakpoint::MD.min_px(), 768.0);
        assert_eq!(Breakpoint::LG.min_px(), 992.0);
        assert_eq!(Breakpoint::XL.min_px(), 1200.0);
        assert_eq!(Breakpoint::XXL.min_px(), 1400.0);
    }

    #[test]
    fn breakpoint_matching_picks_largest_qualifying() {
        assert_eq!(Breakpoint::matching(0.0), Breakpoint::XS);
        assert_eq!(Breakpoint::matching(575.9), Breakpoint::XS);
        assert_eq!(Breakpoint::matching(576.0), Breakpoint::SM);
        assert_eq!(Breakpoint::matching(800.0), Breakpoint::MD);
        assert_eq!(Breakpoint::matching(992.0), Breakpoint::LG);
        assert_eq!(Breakpoint::matching(1200.0), Breakpoint::XL);
        assert_eq!(Breakpoint::matching(1500.0), Breakpoint::XXL);
        assert_eq!(Breakpoint::matching(99_999.0), Breakpoint::XXL);
    }

    #[test]
    fn breakpoint_matches_exact_thresholds() {
        assert!(Breakpoint::MD.matches(768.0));
        assert!(Breakpoint::MD.matches(800.0));
        assert!(!Breakpoint::MD.matches(767.9));
    }

    #[test]
    fn breakpoint_default_is_xs() {
        assert_eq!(Breakpoint::default(), Breakpoint::XS);
    }

    #[test]
    fn breakpoint_ordinals_increase() {
        assert_eq!(Breakpoint::XS.ordinal(), 0);
        assert_eq!(Breakpoint::XXL.ordinal(), 5);
        assert!(Breakpoint::XS < Breakpoint::SM);
        assert!(Breakpoint::SM < Breakpoint::MD);
        assert!(Breakpoint::LG < Breakpoint::XL);
    }

    #[test]
    fn breakpoint_ord_total_order() {
        let mut bps = vec![
            Breakpoint::XL,
            Breakpoint::XS,
            Breakpoint::MD,
            Breakpoint::XXL,
            Breakpoint::SM,
            Breakpoint::LG,
        ];
        bps.sort();
        assert_eq!(
            bps,
            vec![
                Breakpoint::XS,
                Breakpoint::SM,
                Breakpoint::MD,
                Breakpoint::LG,
                Breakpoint::XL,
                Breakpoint::XXL,
            ]
        );
    }

    #[test]
    fn responsive_value_falls_back_to_base() {
        let v: ResponsiveValue<f32> = ResponsiveValue::new(8.0);
        assert_eq!(v.resolve(0.0), 8.0);
        assert_eq!(v.resolve(99_999.0), 8.0);
    }

    #[test]
    fn responsive_value_picks_highest_active_override() {
        let v = ResponsiveValue::new(8.0)
            .at(Breakpoint::MD, 16.0)
            .at(Breakpoint::LG, 24.0);
        assert_eq!(v.resolve(500.0), 8.0); // XS bucket; no override
        assert_eq!(v.resolve(600.0), 8.0); // SM matches but no override
        assert_eq!(v.resolve(800.0), 16.0); // MD active
        assert_eq!(v.resolve(1000.0), 24.0); // LG active overrides MD
        assert_eq!(v.resolve(1300.0), 24.0); // XL active but no XL override → LG wins
    }

    #[test]
    fn responsive_value_at_replaces_existing_override() {
        let v = ResponsiveValue::new(0.0)
            .at(Breakpoint::MD, 10.0)
            .at(Breakpoint::MD, 99.0);
        assert_eq!(v.resolve(800.0), 99.0);
    }

    #[test]
    fn responsive_value_get_borrows() {
        let v =
            ResponsiveValue::new(String::from("base")).at(Breakpoint::MD, String::from("medium"));
        assert_eq!(v.get(500.0), "base");
        assert_eq!(v.get(800.0), "medium");
    }

    #[test]
    fn responsive_value_xs_override_works() {
        // XS override should always apply when no higher breakpoint
        // override exists, even though XS matches every width.
        let v = ResponsiveValue::new(0.0).at(Breakpoint::XS, 5.0);
        assert_eq!(v.resolve(0.0), 5.0);
        assert_eq!(v.resolve(2000.0), 5.0);
    }

    #[test]
    fn responsive_value_default() {
        let v: ResponsiveValue<f32> = ResponsiveValue::default();
        assert_eq!(v.resolve(800.0), 0.0);
    }
}
