//! Public configuration enums for [`ScrollView`](super::ScrollView).

/// Scroll direction configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollDirection {
    /// Vertical scrolling only.
    #[default]
    Vertical,
    /// Horizontal scrolling only.
    Horizontal,
    /// Both vertical and horizontal scrolling.
    Both,
}

/// Scrollbar rendering policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarVisibility {
    /// Never render scrollbars.
    Hidden,
    /// Render scrollbars only when content overflows the viewport.
    #[default]
    Auto,
    /// Render scrollbar tracks for enabled axes even when content fits.
    Always,
}

/// How wheel/trackpad deltas map onto a scroll view's enabled axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollWheelBehavior {
    /// Use only deltas that match the enabled scroll axis.
    #[default]
    NativeAxes,
    /// If the native axis delta is zero, use the cross-axis delta instead.
    ///
    /// This is useful for compact horizontal overflow surfaces such as tab
    /// strips where ordinary mouse wheels should still reveal hidden content.
    CrossAxisFallback,
}

pub(crate) const fn scrollbar_rest_opacity(visibility: ScrollbarVisibility) -> f32 {
    match visibility {
        ScrollbarVisibility::Always => 1.0,
        ScrollbarVisibility::Auto | ScrollbarVisibility::Hidden => 0.0,
    }
}
