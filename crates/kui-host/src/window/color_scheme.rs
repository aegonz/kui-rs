//! The operating system's color scheme, as the host reports it to a
//! window.

/// Resolved operating-system color scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SystemColorScheme {
    /// Light system appearance.
    Light,
    /// Dark system appearance.
    #[default]
    Dark,
}
