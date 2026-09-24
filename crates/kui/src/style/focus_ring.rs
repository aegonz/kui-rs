//! Themable focus-ring definition shared by focusable controls and
//! ring-hosting composites.

use crate::style::{Color, Shadow, Stroke};

/// How a focus ring is drawn around a control's visual boundary.
///
/// One theme-level definition (resolved via
/// [`KuiControlTheme::focus_ring`](crate::environment::KuiControlTheme::focus_ring))
/// so every focusable control renders the same affordance, and so a composite
/// whose visual boundary is a WRAPPER — an icon + field pill, a segmented
/// input — can host the ring on that wrapper instead of the inner primitive.
/// The inner primitive then suppresses its own focused chrome and the wrapper
/// applies `stroke` + `halo` to the rect that already draws its border, which
/// keeps the ring aligned with the control's true boundary by construction.
///
/// Consumers observe a descendant's focus through
/// [`FocusState`](crate::state::FocusState) and apply this style
/// conditionally; see the sync-modal date inputs in client-app for the
/// canonical hosting pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusRingStyle {
    /// The crisp ring line, drawn where the control draws its border.
    pub stroke: Stroke,
    /// Soft outer halo(s), painted outside the bounds — usually spread-only
    /// [`Shadow::ring`]s.
    pub halo: Vec<Shadow>,
}

impl Default for FocusRingStyle {
    /// Matches [`TextFieldStyle`](crate::TextFieldStyle)'s default focused
    /// border color: a 1px line plus a subtle 2px halo.
    fn default() -> Self {
        let accent = Color::rgb(0x89, 0xb4, 0xfa);
        Self {
            stroke: Stroke::new(accent, 1.0),
            halo: vec![Shadow::ring(2.0, Color::rgba(0x89, 0xb4, 0xfa, 0x40))],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ring_is_thin_line_plus_soft_halo() {
        let ring = FocusRingStyle::default();
        assert_eq!(ring.stroke.width, 1.0);
        assert_eq!(ring.halo.len(), 1);
        assert_eq!(ring.halo[0].spread_radius, 2.0);
        assert_eq!(ring.halo[0].blur_radius, 0.0);
        assert!(ring.halo[0].color.a < 0xff, "halo is translucent");
    }
}
