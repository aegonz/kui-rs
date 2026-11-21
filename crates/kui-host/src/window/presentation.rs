//! How the OS presents a window: in a window or full screen.

/// OS presentation state for a desktop window. A zoomed window is
/// [`Self::Windowed`]: the compositor still composites it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowPresentation {
    /// A window on the desktop, zoomed or not.
    #[default]
    Windowed,
    /// OS full screen (its own space).
    Fullscreen,
}
