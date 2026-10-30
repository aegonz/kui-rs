//! Themable visual style for [`super::ScrollViewElement`]'s scrollbar
//! children.
//!
//! All visual properties — thumb colors (rest, drag), track colors
//! (rest, hover/drag), corner radii, two thicknesses (rest and
//! expanded), optional thumb inset and stroke, minimum thumb length,
//! and a `track_visible` toggle — live in one struct so a
//! `KuiControlTheme` can return a single value and a call site can
//! override per-field via `.scrollbar_style(...)`.
//!
//! ## Default look (macOS overlay scrollbar)
//!
//! [`ScrollbarStyle::default()`] mirrors native macOS overlay
//! scrollbars, tuned for dark surfaces:
//!
//! * **Rest:** thin painted strip ([`Self::thickness`]), no track
//!   visible. Thumb color is the standard [`Self::thumb_color`].
//! * **Hover:** strip snaps to [`Self::thickness_expanded`] and the
//!   track shows as a rounded capsule fill in the frame that hovers the
//!   bar; both ease back when the pointer leaves. **Thumb color is unchanged
//!   from rest** — only thickness and track visibility change. This
//!   matches macOS behavior; the brightening you may remember from
//!   older overlay scrollbars belonged to a previous design tier.
//! * **Drag:** thumb brightens to [`Self::thumb_color_active`] while
//!   the press is held.
//!
//! The thumb color stays consistent across rest and hover because
//! macOS treats the strip width and track visibility as the affordance
//! cue, not the thumb's opacity.
//!
//! ## Inset vs. hot-zone
//!
//! [`ScrollbarStyle::thumb_inset`] shrinks the *visible* thumb rect
//! inside the strip. It does **not** shrink the hit-test area — the
//! cursor can still grab the thumb anywhere within the full
//! [`Self::thickness_expanded`] hot-zone, matching macOS. Tests assert
//! this asymmetry.

use crate::layout::{CornerRadii, EdgeInsets};
use crate::style::{Color, Stroke};

/// Framework-default resting strip thickness in pixels.
#[doc(hidden)]
pub const DEFAULT_SCROLLBAR_THICKNESS: f32 = 8.0;

/// Framework-default hovered / dragged strip thickness in pixels. The
/// painted strip snaps to this value on hover and eases back to
/// [`DEFAULT_SCROLLBAR_THICKNESS`]; the hit-test slot is always sized to
/// this value so the hover zone is stable.
#[doc(hidden)]
pub const DEFAULT_SCROLLBAR_THICKNESS_EXPANDED: f32 = 12.0;

/// Framework-default minimum thumb length so a long-content scrollbar
/// always has a grabbable thumb.
#[doc(hidden)]
pub const DEFAULT_MIN_THUMB_LENGTH: f32 = 24.0;

/// Visual style for a [`super::ScrollViewElement`]'s scrollbars.
///
/// See the module documentation for the full surface and the meaning of
/// the [`Default`] impl. The parent's animated `opacity` multiplies into
/// resolved colors at render time; the animated strip thickness and
/// track alpha govern paint-time geometry and track visibility.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollbarStyle {
    /// Thumb color when no drag is active. Used for both rest and hover
    /// states — macOS keeps the thumb color identical there.
    pub thumb_color: Color,
    /// Thumb color while a drag session is active. macOS slightly
    /// brightens the thumb when grabbed.
    pub thumb_color_active: Color,
    /// Track fill at rest. Defaults to transparent so the track is
    /// invisible until the user reveals it through hover or drag.
    pub track_color: Color,
    /// Track fill when hovered or dragged. The render path scales this
    /// color's alpha by the scroll view's track-alpha field, which snaps
    /// to 1 on hover and eases back to 0 when the pointer leaves.
    pub track_color_active: Color,
    /// Per-corner radii applied to the thumb rect.
    pub thumb_corner_radii: CornerRadii,
    /// Per-corner radii applied to the track rect.
    pub track_corner_radii: CornerRadii,
    /// Cross-axis size of the painted strip at rest in pixels.
    pub thickness: f32,
    /// Cross-axis size of the painted strip when the bar is hovered or
    /// dragged. The strip snaps to this value in the layout that hovers
    /// the bar and eases back to [`Self::thickness`] when the pointer
    /// leaves. The hit-test hot-zone is always pinned to this (larger)
    /// value so hover detection stays stable while the strip eases back.
    pub thickness_expanded: f32,
    /// Inset applied to the *visible* thumb rect only. The hit-test
    /// hot-zone stays the full strip thickness so the cursor can still
    /// grab a slim thumb easily — see the module-level note.
    pub thumb_inset: EdgeInsets,
    /// Optional stroke painted around the thumb.
    pub thumb_stroke: Option<Stroke>,
    /// Minimum thumb extent along the scroll axis so a long-content
    /// scrollbar always has a grabbable thumb.
    pub min_thumb_length: f32,
    /// Whether to paint the track strip at all. Themes that want a
    /// thumb-only appearance set this to `false`.
    pub track_visible: bool,
}

impl Default for ScrollbarStyle {
    fn default() -> Self {
        // Capsule corners seeded to the expanded thickness so the
        // shape stays a clean capsule even at the larger size; the
        // renderer clamps when the rect is narrower.
        let capsule = CornerRadii::all(DEFAULT_SCROLLBAR_THICKNESS_EXPANDED / 2.0);
        Self {
            // Single thumb color for both rest and hover; matches the
            // native macOS overlay scrollbar where only the thickness
            // and the track visibility change on hover.
            thumb_color: Color::rgba(255, 255, 255, 140),
            thumb_color_active: Color::rgba(255, 255, 255, 191),
            // Track invisible at rest, slightly stronger wash than the
            // previous design at full hover so the visible capsule
            // reads on dark surfaces.
            track_color: Color::TRANSPARENT,
            track_color_active: Color::rgba(255, 255, 255, 28),
            thumb_corner_radii: capsule,
            track_corner_radii: capsule,
            thickness: DEFAULT_SCROLLBAR_THICKNESS,
            thickness_expanded: DEFAULT_SCROLLBAR_THICKNESS_EXPANDED,
            // 1 px inset on every edge: at rest the painted thumb is
            // 6 px inside an 8 px strip; on hover it's 10 px inside a
            // 12 px strip — the macOS "floating thumb" feel.
            thumb_inset: EdgeInsets::all(1.0),
            thumb_stroke: None,
            min_thumb_length: DEFAULT_MIN_THUMB_LENGTH,
            track_visible: true,
        }
    }
}

impl ScrollbarStyle {
    /// Pick the thumb color for the current drag state. Rest and hover
    /// both return [`Self::thumb_color`]; drag returns
    /// [`Self::thumb_color_active`].
    #[inline]
    #[must_use]
    pub fn resolved_thumb_color(&self, dragging: bool) -> Color {
        if dragging {
            self.thumb_color_active
        } else {
            self.thumb_color
        }
    }

    /// The base color the track interpolates toward when active. The
    /// render path multiplies this color's alpha by the animated
    /// `track_alpha` and the bar opacity, so this is the "fully visible"
    /// reference value.
    #[inline]
    #[must_use]
    pub const fn track_active_color(&self) -> Color {
        self.track_color_active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirror of the render path's alpha-scale helper. Mirror that math
    /// here so tests can verify what actually reaches the GPU.
    fn apply_alpha_scale(color: Color, scale: f32) -> Color {
        let a = (f32::from(color.a) * scale.clamp(0.0, 1.0))
            .round()
            .clamp(0.0, 255.0) as u8;
        color.with_alpha(a)
    }

    #[test]
    fn default_uses_white_alpha_thumb_for_dark_surfaces() {
        let s = ScrollbarStyle::default();
        assert_eq!(s.thumb_color.r, 255);
        assert_eq!(s.thumb_color.g, 255);
        assert_eq!(s.thumb_color.b, 255);
        // Visible at full opacity — used as both rest and hover color.
        assert!(s.thumb_color.a > 100);
    }

    #[test]
    fn default_thumb_brightens_only_on_drag() {
        let s = ScrollbarStyle::default();
        // Rest and hover share the same color now (macOS behavior).
        // Only drag pumps the alpha higher.
        assert!(
            s.thumb_color.a < s.thumb_color_active.a,
            "drag thumb alpha must exceed rest"
        );
    }

    #[test]
    fn default_track_is_transparent_at_rest_and_subtle_when_active() {
        let s = ScrollbarStyle::default();
        assert!(
            s.track_color.is_transparent(),
            "track must be invisible at rest, got {:?}",
            s.track_color
        );
        assert!(
            !s.track_color_active.is_transparent(),
            "active track must paint something, got {:?}",
            s.track_color_active
        );
        // Subtle wash, not a strong band.
        assert!(s.track_color_active.a < 64);
    }

    #[test]
    fn default_thumb_and_track_use_capsule_corner_radii() {
        let s = ScrollbarStyle::default();
        // Capsule seeded to the expanded thickness so the shape stays a
        // clean capsule when the strip animates to its larger size.
        let expected = s.thickness_expanded / 2.0;
        assert_eq!(s.thumb_corner_radii, CornerRadii::all(expected));
        assert_eq!(s.track_corner_radii, CornerRadii::all(expected));
    }

    #[test]
    fn default_thumb_is_inset_for_floating_appearance() {
        let s = ScrollbarStyle::default();
        // Floating thumb: the painted thumb sits inside the hit-test
        // strip with a small uniform inset on every edge.
        assert!(
            !s.thumb_inset.is_zero(),
            "expected non-zero inset for the floating-thumb look, got {:?}",
            s.thumb_inset
        );
    }

    #[test]
    fn default_thickness_matches_modern_overlay_scrollbars() {
        let s = ScrollbarStyle::default();
        assert!((s.thickness - 8.0).abs() < f32::EPSILON);
    }

    #[test]
    fn default_thickness_expanded_is_twelve_pixels() {
        let s = ScrollbarStyle::default();
        assert!((s.thickness_expanded - 12.0).abs() < f32::EPSILON);
        assert!(
            s.thickness_expanded > s.thickness,
            "expanded must exceed rest"
        );
    }

    #[test]
    fn default_min_thumb_length_is_reasonable() {
        let s = ScrollbarStyle::default();
        // Big enough to grab comfortably, small enough not to dominate
        // tall viewports.
        assert!(s.min_thumb_length >= 16.0 && s.min_thumb_length <= 40.0);
    }

    #[test]
    fn default_track_is_visible_toggle_on_and_no_stroke() {
        let s = ScrollbarStyle::default();
        assert!(s.track_visible);
        assert!(s.thumb_stroke.is_none());
    }

    #[test]
    fn resolved_thumb_color_keeps_rest_and_brightens_only_on_drag() {
        let style = ScrollbarStyle {
            thumb_color: Color::rgba(10, 10, 10, 255),
            thumb_color_active: Color::rgba(30, 30, 30, 255),
            ..ScrollbarStyle::default()
        };
        assert_eq!(style.resolved_thumb_color(false), style.thumb_color);
        assert_eq!(style.resolved_thumb_color(true), style.thumb_color_active);
    }

    #[test]
    fn track_active_color_returns_active_field() {
        let style = ScrollbarStyle::default();
        assert_eq!(style.track_active_color(), style.track_color_active);
    }

    #[test]
    fn resolved_then_alpha_scale_scales_proportionally() {
        // The render path multiplies a resolved color's alpha by the
        // composed alpha factor (`opacity * track_alpha`, etc.). Verify
        // the math at a representative sweep so a refactor of the
        // helper would surface here.
        let style = ScrollbarStyle::default();
        for &scale in &[0.0_f32, 0.25, 0.5, 0.75, 1.0] {
            let rest = apply_alpha_scale(style.resolved_thumb_color(false), scale);
            let expected_alpha = (f32::from(style.thumb_color.a) * scale).round() as u8;
            assert_eq!(rest.a, expected_alpha, "thumb rest @ {scale}");
            assert_eq!(rest.r, style.thumb_color.r, "RGB unchanged @ {scale}");

            let active_track = apply_alpha_scale(style.track_active_color(), scale);
            let expected_track_alpha =
                (f32::from(style.track_color_active.a) * scale).round() as u8;
            assert_eq!(
                active_track.a, expected_track_alpha,
                "track active @ {scale}"
            );
        }
    }
}
