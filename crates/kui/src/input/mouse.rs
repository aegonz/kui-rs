//! Mouse input primitives.
//!
//! Positional/button events are represented once by
//! [`crate::component::InputEvent`]; this module owns only the normalized
//! button, scroll-delta, and gesture-phase value types shared by those events.

/// Identifies which mouse button triggered an event.
///
/// This enum provides a platform-independent representation of mouse buttons,
/// supporting standard buttons as well as additional buttons found on gaming
/// or productivity mice.
///
/// # Standard Buttons
///
/// - [`Left`](MouseButton::Left): Primary button (usually left)
/// - [`Right`](MouseButton::Right): Secondary button (usually right)
/// - [`Middle`](MouseButton::Middle): Middle button / wheel click
///
/// # Extended Buttons
///
/// - [`Back`](MouseButton::Back): Browser back / thumb button 1
/// - [`Forward`](MouseButton::Forward): Browser forward / thumb button 2
/// - [`Other`](MouseButton::Other): Additional buttons (button ID in payload)
///
/// # Example
///
/// ```ignore
/// match button {
///     MouseButton::Left => handle_primary_action(),
///     MouseButton::Right => show_context_menu(),
///     _ => {}
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Primary mouse button (typically left).
    ///
    /// Used for selection, activation, and dragging operations.
    Left,

    /// Secondary mouse button (typically right).
    ///
    /// Commonly used to open context menus.
    Right,

    /// Middle mouse button (wheel click).
    ///
    /// Often used for panning, opening links in new tabs,
    /// or auto-scroll functionality.
    Middle,

    /// Back navigation button.
    ///
    /// Found on mice with additional thumb buttons.
    /// Typically mapped to browser/application back navigation.
    Back,

    /// Forward navigation button.
    ///
    /// Found on mice with additional thumb buttons.
    /// Typically mapped to browser/application forward navigation.
    Forward,

    /// Additional mouse button with a numeric identifier.
    ///
    /// The `u16` value is a button ID assigned by the operating system
    /// for buttons beyond the standard set. IDs are not guaranteed to
    /// be consistent across different mice or platforms.
    Other(u16),
}

impl From<winit::event::MouseButton> for MouseButton {
    /// Converts a winit mouse button to a kui mouse button.
    fn from(button: winit::event::MouseButton) -> Self {
        match button {
            winit::event::MouseButton::Left => Self::Left,
            winit::event::MouseButton::Right => Self::Right,
            winit::event::MouseButton::Middle => Self::Middle,
            winit::event::MouseButton::Back => Self::Back,
            winit::event::MouseButton::Forward => Self::Forward,
            winit::event::MouseButton::Other(id) => Self::Other(id),
        }
    }
}

/// Lifecycle phase of a normalized scroll transaction.
///
/// Stateful pointer gestures map their explicit start/update/end lifecycle to
/// this type after normalization. Stateless [`crate::component::PointerSignalEvent`]
/// samples normalize to [`Self::Moved`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TouchPhase {
    /// The gesture just started (finger touched trackpad).
    Started,
    /// The transaction is ongoing, or this is a stateless signal sample.
    Moved,
    /// The gesture ended (finger lifted from trackpad).
    Ended,
    /// The gesture was cancelled.
    Cancelled,
}

/// Scroll input delta from mouse wheel or touchpad.
///
/// Scroll events can come from different input devices with different
/// granularities. This enum distinguishes between:
///
/// - **Line-based scrolling**: Traditional mouse wheels that scroll in
///   discrete "clicks" or lines
/// - **Pixel-based scrolling**: Touchpads and high-precision scroll wheels
///   that provide smooth, continuous scrolling
///
/// # Coordinate System
///
/// KUI preserves winit's content-motion convention:
///
/// - **Positive X**: Content moves right, revealing content to the left
/// - **Negative X**: Content moves left, revealing content to the right
/// - **Positive Y**: Content moves down, revealing content above
/// - **Negative Y**: Content moves up, revealing content below
///
/// # Example
///
/// ```ignore
/// match delta {
///     ScrollDelta::Lines { x, y } => {
///         // Multiply by line height for pixel offset
///         let pixels_y = y * LINE_HEIGHT;
///         scroll_content(x * LINE_WIDTH, pixels_y);
///     }
///     ScrollDelta::Pixels { x, y } => {
///         // Use pixel values directly
///         scroll_content(x as f32, y as f32);
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollDelta {
    /// Scroll delta in logical lines.
    ///
    /// Typically produced by traditional mouse scroll wheels. Each "click"
    /// of the wheel produces a delta of approximately 1.0 in the scrolled
    /// direction. Values are usually integers but may be fractional for
    /// mice with free-spinning wheels.
    Lines {
        /// Horizontal scroll amount in lines (positive = right).
        x: f32,
        /// Vertical scroll amount in lines (positive = down).
        y: f32,
    },

    /// Scroll delta in logical pixels.
    ///
    /// Produced by touchpads, high-precision scroll wheels, and touch
    /// screens. Platform adapters must convert device/physical coordinates
    /// into the window's logical coordinate space before constructing this
    /// variant, matching pointer positions and layout geometry.
    Pixels {
        /// Horizontal scroll amount in pixels (positive = right).
        x: f64,
        /// Vertical scroll amount in pixels (positive = down).
        y: f64,
    },
}

impl ScrollDelta {
    /// Convert this delta to logical pixels using KUI's default line height.
    ///
    /// The returned values preserve the same content-motion sign convention as
    /// the source delta.
    #[inline]
    pub fn content_delta_pixels(&self) -> (f32, f32) {
        const LINE_SCROLL_PIXELS: f32 = 20.0;

        match self {
            Self::Lines { x, y } => (*x * LINE_SCROLL_PIXELS, *y * LINE_SCROLL_PIXELS),
            Self::Pixels { x, y } => (*x as f32, *y as f32),
        }
    }
}
