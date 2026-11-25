//! [`Spacer`]: a zero-segment flexible or fixed gap.

use kui_core::layout::Size;
use kui_core::phase::{Body, MeasureCx, Rd, lane};

use crate::look::WidgetProps;
use crate::widget::Widget;

/// A zero-segment layout gap: flexible when given a flex factor
/// (`ui.flex(1).add(Spacer::new())`), or fixed to a preferred [`Size`].
///
/// Mounted with no segment, no flags and no record reserve, so it never runs
/// Paint, Props or input dispatch and allocates nothing. It reads no theme
/// scope, so a feel or scheme switch never touches it and it works under
/// [`crate::Look::BARE`].
///
/// ```
/// use kui_core::layout::Size;
/// use kui_widgets::Spacer;
///
/// assert_eq!(Spacer::new().size, Size::ZERO);
/// assert_eq!(Spacer::width(12.0).size, Size::new(12.0, 0.0));
/// assert_eq!(Spacer::height(8.0).size, Size::new(0.0, 8.0));
/// assert_eq!(Spacer::square(16.0).size, Size::new(16.0, 16.0));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Spacer {
    /// Preferred gap size in logical points (`Size::ZERO` for a flexible gap).
    pub size: Size,
}

impl Spacer {
    /// A flexible gap (`0 × 0` preferred): expands to its flex share in a
    /// [`kui_core::layout::Flex`] parent and collapses to minimum constraints
    /// otherwise.
    #[must_use]
    pub const fn new() -> Self {
        Self { size: Size::ZERO }
    }

    /// A fixed gap of `size` logical points (clamped to incoming constraints).
    #[must_use]
    pub const fn fixed(size: Size) -> Self {
        Self { size }
    }

    /// A horizontal gap `width` logical points wide (`0` tall).
    #[must_use]
    pub const fn width(width: f32) -> Self {
        Self::fixed(Size::new(width, 0.0))
    }

    /// A vertical gap `height` logical points tall (`0` wide).
    #[must_use]
    pub const fn height(height: f32) -> Self {
        Self::fixed(Size::new(0.0, height))
    }

    /// A square gap `side × side` logical points.
    #[must_use]
    pub const fn square(side: f32) -> Self {
        Self::fixed(Size::new(side, side))
    }
}

impl Widget for Spacer {
    type Body = SpacerBody;

    fn make() -> SpacerBody {
        SpacerBody
    }
}

/// [`Spacer`]'s zero-sized body: Measure only, no segment, no paint.
pub struct SpacerBody;

impl Body for SpacerBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = rd.widget::<Spacer>().size;
        let clamp = |value: f32| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                0.0
            }
        };
        cx.constraints()
            .constrain(Size::new(clamp(size.width), clamp(size.height)))
    }
}
