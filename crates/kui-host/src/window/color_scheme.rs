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

impl From<winit::window::Theme> for SystemColorScheme {
    /// The scheme of winit's `ThemeChanged`, for the host's
    /// `WindowEvent::ThemeChanged`.
    fn from(theme: winit::window::Theme) -> Self {
        match theme {
            winit::window::Theme::Light => Self::Light,
            winit::window::Theme::Dark => Self::Dark,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winit_themes_map_to_their_schemes() {
        assert_eq!(
            SystemColorScheme::from(winit::window::Theme::Light),
            SystemColorScheme::Light
        );
        assert_eq!(
            SystemColorScheme::from(winit::window::Theme::Dark),
            SystemColorScheme::Dark
        );
    }
}
