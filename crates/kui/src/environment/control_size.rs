//! Framework-wide control sizing tokens.
//!
//! `ControlSize` is the SwiftUI-style size ladder shared by every themed
//! KUI control (Button, TextField, Switch, Checkbox, etc.). One ladder,
//! one source of truth — controls don't carry their own private enums.
//!
//! `ControlSize` lives in the [`Environment`](super::Environment), so a
//! `.control_size(Small)` modifier on a subtree shrinks every control
//! beneath it. `Density::Compact` shifts the effective rung down one step
//! at the theme boundary.
//!
//! # Token table
//!
//! Each rung bundles font + padding + min-size + corner radius in lockstep,
//! matching how SwiftUI / Flutter / Material 3 / Tailwind UI do it
//! (coordinated tokens, not strict-em derivation):
//!
//! | Rung    | font | padding (h/v) | min size | corner |
//! |---------|------|---------------|----------|--------|
//! | Mini    | 11   | 8/4           | 40 × 24  | 4      |
//! | Small   | 12   | 10/6          | 50 × 28  | 5      |
//! | Regular | 14   | 16/8          | 60 × 32  | 6      |
//! | Large   | 16   | 20/10         | 76 × 40  | 8      |

use crate::layout::{EdgeInsets, Size};

/// Control sizing rung. `Regular` is the default, matching
/// Bootstrap-default / Material-2-standard chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlSize {
    /// Compact rung for dense layouts and toolbars.
    Mini,
    /// Slightly compact rung.
    Small,
    /// Default rung — Bootstrap/Material-standard.
    #[default]
    Regular,
    /// Large touch-friendly rung.
    Large,
}

impl ControlSize {
    /// Font size in logical points for this rung.
    #[must_use]
    pub const fn font_size(self) -> f32 {
        match self {
            Self::Mini => 11.0,
            Self::Small => 12.0,
            Self::Regular => 14.0,
            Self::Large => 16.0,
        }
    }

    /// Internal padding for this rung (horizontal / vertical).
    #[must_use]
    pub const fn padding(self) -> EdgeInsets {
        match self {
            Self::Mini => EdgeInsets::symmetric(8.0, 4.0),
            Self::Small => EdgeInsets::symmetric(10.0, 6.0),
            Self::Regular => EdgeInsets::symmetric(16.0, 8.0),
            Self::Large => EdgeInsets::symmetric(20.0, 10.0),
        }
    }

    /// Minimum control size for this rung.
    #[must_use]
    pub const fn min_size(self) -> Size {
        match self {
            Self::Mini => Size::new(40.0, 24.0),
            Self::Small => Size::new(50.0, 28.0),
            Self::Regular => Size::new(60.0, 32.0),
            Self::Large => Size::new(76.0, 40.0),
        }
    }

    /// Corner radius for this rung.
    #[must_use]
    pub const fn corner_radius(self) -> f32 {
        match self {
            Self::Mini => 4.0,
            Self::Small => 5.0,
            Self::Regular => 6.0,
            Self::Large => 8.0,
        }
    }
}

/// Visual density preference applied on top of [`ControlSize`].
///
/// `Compact` shifts each rung down one step at theme boundaries, matching
/// Material 3's density tokens and SwiftUI's compact-by-platform default.
/// Useful for information-dense surfaces (settings rows, terminals,
/// dashboards) without rewriting per-control style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Density {
    /// No size shift — themes pick their natural rung.
    #[default]
    Standard,
    /// Tighten by one rung. `Mini` stays `Mini` (already at the floor).
    Compact,
}

impl Density {
    /// Resolve the effective `ControlSize` after applying this density to a
    /// requested rung.
    ///
    /// `Compact` collapses one rung down (`Large -> Regular -> Small ->
    /// Mini`); `Mini` is the floor and stays `Mini`. `Standard` returns the
    /// requested rung unchanged.
    #[must_use]
    pub const fn apply(self, size: ControlSize) -> ControlSize {
        match self {
            Self::Standard => size,
            Self::Compact => match size {
                ControlSize::Large => ControlSize::Regular,
                ControlSize::Regular => ControlSize::Small,
                ControlSize::Small | ControlSize::Mini => ControlSize::Mini,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_size_default_is_regular() {
        assert_eq!(ControlSize::default(), ControlSize::Regular);
    }

    #[test]
    fn control_size_token_table_is_in_lockstep() {
        // Each rung's font/padding/min/corner are bundled together — pinning
        // the table prevents drift between this file and the `Environment`
        // consumer side (theme defaults, Button rung resolution).
        assert_eq!(ControlSize::Mini.font_size(), 11.0);
        assert_eq!(ControlSize::Small.font_size(), 12.0);
        assert_eq!(ControlSize::Regular.font_size(), 14.0);
        assert_eq!(ControlSize::Large.font_size(), 16.0);

        assert_eq!(ControlSize::Mini.padding(), EdgeInsets::symmetric(8.0, 4.0));
        assert_eq!(
            ControlSize::Regular.padding(),
            EdgeInsets::symmetric(16.0, 8.0)
        );
        assert_eq!(
            ControlSize::Large.padding(),
            EdgeInsets::symmetric(20.0, 10.0)
        );

        assert_eq!(ControlSize::Mini.min_size(), Size::new(40.0, 24.0));
        assert_eq!(ControlSize::Regular.min_size(), Size::new(60.0, 32.0));
        assert_eq!(ControlSize::Large.min_size(), Size::new(76.0, 40.0));

        assert_eq!(ControlSize::Mini.corner_radius(), 4.0);
        assert_eq!(ControlSize::Regular.corner_radius(), 6.0);
        assert_eq!(ControlSize::Large.corner_radius(), 8.0);
    }

    #[test]
    fn density_default_is_standard() {
        assert_eq!(Density::default(), Density::Standard);
    }

    #[test]
    fn standard_density_passes_size_through_unchanged() {
        assert_eq!(
            Density::Standard.apply(ControlSize::Mini),
            ControlSize::Mini
        );
        assert_eq!(
            Density::Standard.apply(ControlSize::Small),
            ControlSize::Small
        );
        assert_eq!(
            Density::Standard.apply(ControlSize::Regular),
            ControlSize::Regular
        );
        assert_eq!(
            Density::Standard.apply(ControlSize::Large),
            ControlSize::Large
        );
    }

    #[test]
    fn compact_density_shifts_one_rung_down_with_mini_floor() {
        assert_eq!(
            Density::Compact.apply(ControlSize::Large),
            ControlSize::Regular
        );
        assert_eq!(
            Density::Compact.apply(ControlSize::Regular),
            ControlSize::Small
        );
        assert_eq!(
            Density::Compact.apply(ControlSize::Small),
            ControlSize::Mini
        );
        assert_eq!(Density::Compact.apply(ControlSize::Mini), ControlSize::Mini);
    }
}
