//! Typed flex layout values.

/// A layout length value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Length {
    /// Let the child pick its intrinsic size.
    #[default]
    Auto,
    /// Fixed logical pixels.
    Px(f32),
    /// Percentage of the parent content box on the relevant axis.
    Percent(f32),
}

impl Length {
    /// Resolve this length against a parent size.
    #[inline]
    pub fn resolve(self, parent: f32) -> Option<f32> {
        match self {
            Self::Auto => None,
            Self::Px(value) => Some(value.max(0.0)),
            Self::Percent(percent) => Some((parent * percent).max(0.0)),
        }
    }
}

/// Main-axis direction for [`Flex`](crate::component::layout::Flex).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlexDirection {
    /// Children flow left-to-right.
    #[default]
    Row,
    /// Children flow top-to-bottom.
    Column,
}

/// Flex line wrapping behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlexWrap {
    /// Keep children on one flex line.
    #[default]
    NoWrap,
    /// Wrap children into additional flex lines when space runs out.
    Wrap,
}

/// Main-axis distribution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JustifyContent {
    /// Pack at the start.
    #[default]
    Start,
    /// Center as a group.
    Center,
    /// Pack at the end.
    End,
    /// Distribute extra space between children.
    SpaceBetween,
    /// Distribute extra space around children.
    SpaceAround,
    /// Distribute extra space evenly before, between, and after children.
    SpaceEvenly,
}

/// Cross-axis item alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlignItems {
    /// Align items at the cross-axis start.
    #[default]
    Start,
    /// Align items at the cross-axis center.
    Center,
    /// Align items at the cross-axis end.
    End,
    /// Stretch items to fill the flex line cross size.
    Stretch,
}

/// Cross-axis line distribution for wrapped flex layouts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlignContent {
    /// Pack lines at the cross-axis start.
    #[default]
    Start,
    /// Center lines as a group.
    Center,
    /// Pack lines at the cross-axis end.
    End,
    /// Stretch lines to fill cross-axis space.
    Stretch,
    /// Distribute extra space between lines.
    SpaceBetween,
    /// Distribute extra space around lines.
    SpaceAround,
}

/// Per-child flex participation and constraints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlexItemStyle {
    /// Share of positive free space this item receives.
    pub grow: f32,
    /// Share of negative free space this item gives up.
    pub shrink: f32,
    /// Base main-axis size.
    pub basis: Length,
    /// Main-axis independent width minimum.
    pub min_width: Option<f32>,
    /// Main-axis independent width maximum.
    pub max_width: Option<f32>,
    /// Main-axis independent height minimum.
    pub min_height: Option<f32>,
    /// Main-axis independent height maximum.
    pub max_height: Option<f32>,
}

impl FlexItemStyle {
    /// Browser-like default: `flex: 0 1 auto`.
    pub const DEFAULT: Self = Self {
        grow: 0.0,
        shrink: 1.0,
        basis: Length::Auto,
        min_width: None,
        max_width: None,
        min_height: None,
        max_height: None,
    };

    /// Create a flex item style.
    #[inline]
    pub fn new(grow: f32, shrink: f32, basis: Length) -> Self {
        Self {
            grow: grow.max(0.0),
            shrink: shrink.max(0.0),
            basis,
            ..Self::DEFAULT
        }
    }

    /// Set grow.
    #[inline]
    #[must_use]
    pub fn grow(mut self, grow: f32) -> Self {
        self.grow = grow.max(0.0);
        self
    }

    /// Set shrink.
    #[inline]
    #[must_use]
    pub fn shrink(mut self, shrink: f32) -> Self {
        self.shrink = shrink.max(0.0);
        self
    }

    /// Set basis.
    #[inline]
    #[must_use]
    pub const fn basis(mut self, basis: Length) -> Self {
        self.basis = basis;
        self
    }

    /// Main-axis minimum for a direction.
    #[inline]
    pub fn min_main(self, direction: FlexDirection) -> Option<f32> {
        match direction {
            FlexDirection::Row => self.min_width,
            FlexDirection::Column => self.min_height,
        }
    }

    /// Main-axis maximum for a direction.
    #[inline]
    pub fn max_main(self, direction: FlexDirection) -> Option<f32> {
        match direction {
            FlexDirection::Row => self.max_width,
            FlexDirection::Column => self.max_height,
        }
    }

    /// Merge explicit flex participation with constraints inherited from a
    /// wrapper such as `Frame`.
    #[inline]
    pub fn with_constraints_from(mut self, constraints: Self) -> Self {
        self.min_width = self.min_width.or(constraints.min_width);
        self.max_width = self.max_width.or(constraints.max_width);
        self.min_height = self.min_height.or(constraints.min_height);
        self.max_height = self.max_height.or(constraints.max_height);
        self
    }
}

impl Default for FlexItemStyle {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_resolves_against_parent_size() {
        assert_eq!(Length::Auto.resolve(100.0), None);
        assert_eq!(Length::Px(24.0).resolve(100.0), Some(24.0));
        assert_eq!(Length::Percent(0.25).resolve(100.0), Some(25.0));
    }

    #[test]
    fn flex_item_style_clamps_negative_factors() {
        let style = FlexItemStyle::new(-1.0, -2.0, Length::Auto);
        assert_eq!(style.grow, 0.0);
        assert_eq!(style.shrink, 0.0);
    }
}
