//! Paint type for filling shapes (solid colors and gradients).
//!
//! `Paint` is the unified fill descriptor used everywhere a shape can be
//! filled. It folds three CSS-shaped concepts into one:
//!
//! - `Solid(Color)` – the simple case, equivalent to a single color fill.
//! - `LinearGradient` – CSS `linear-gradient(angle, stops…)`. Stops are
//!   specified in `[0.0, 1.0]` along an axis defined by `angle_radians`.
//! - `RadialGradient` – CSS `radial-gradient(...)`. Stops radiate from a
//!   `center` (in unit-box coordinates) outward. The shape can be a fixed
//!   ellipse with explicit radii or a CSS-style sizing keyword.
//!
//! Most APIs accept `impl Into<Paint>` so existing `Color`-based call sites
//! keep working unchanged. `From<Color> for Paint` produces `Paint::Solid`.

use super::Color;

/// One color stop in a gradient. `offset` is the position along the gradient
/// axis in `[0.0, 1.0]` (clamped at sample time).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Position along the gradient axis, `0.0` = start, `1.0` = end.
    pub offset: f32,
    /// Color sampled at `offset`.
    pub color: Color,
}

impl GradientStop {
    /// Create a new stop.
    #[inline]
    pub const fn new(offset: f32, color: Color) -> Self {
        Self { offset, color }
    }
}

/// A point in unit-box coordinates (0,0 = top-left of the rect, 1,1 =
/// bottom-right). Used to position the center of a radial gradient inside
/// the box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnitPoint {
    /// `0.0` = left edge, `1.0` = right edge.
    pub x: f32,
    /// `0.0` = top edge, `1.0` = bottom edge.
    pub y: f32,
}

impl UnitPoint {
    /// Center of the box.
    pub const CENTER: Self = Self::new(0.5, 0.5);
    /// Top-left corner of the box.
    pub const TOP_LEFT: Self = Self::new(0.0, 0.0);
    /// Top-right corner of the box.
    pub const TOP_RIGHT: Self = Self::new(1.0, 0.0);
    /// Bottom-left corner of the box.
    pub const BOTTOM_LEFT: Self = Self::new(0.0, 1.0);
    /// Bottom-right corner of the box.
    pub const BOTTOM_RIGHT: Self = Self::new(1.0, 1.0);

    /// Create a unit-coordinate point.
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Sizing rule for a radial gradient. Equivalent to the CSS
/// `radial-gradient(<size> at <position>, ...)` size term.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadialSize {
    /// Explicit elliptical radii in logical pixels.
    Ellipse {
        /// Horizontal radius.
        rx: f32,
        /// Vertical radius.
        ry: f32,
    },
    /// CSS `<percentage> <percentage>` size – radii expressed as a fraction
    /// of the gradient box width / height. `1.0` = 100%. Lets the gradient
    /// scale with the container the way CSS percentages do.
    Percent {
        /// Horizontal radius as a fraction of `box_width` (`1.0` = full width).
        rx_pct: f32,
        /// Vertical radius as a fraction of `box_height` (`1.0` = full height).
        ry_pct: f32,
    },
    /// CSS `closest-side` – stretch to the nearest edge of the box.
    ClosestSide,
    /// CSS `farthest-side` – `rx` = distance to the farthest x-edge,
    /// `ry` = distance to the farthest y-edge. The ellipse touches the
    /// farthest sides on both axes.
    FarthestSide,
    /// CSS `farthest-corner` – the gradient ellipse passes through the
    /// farthest corner from the centre, preserving the aspect of the
    /// `farthest-side` ellipse. Equivalent to scaling the `farthest-side`
    /// ellipse by √2 (since `dx_corner = rx_side` and `dy_corner = ry_side`).
    FarthestCorner,
}

/// Resolved (in pixels) elliptical radii for a [`RadialSize`] inside a box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedRadii {
    /// Horizontal radius in logical pixels.
    pub rx: f32,
    /// Vertical radius in logical pixels.
    pub ry: f32,
}

impl RadialSize {
    /// Resolve this size against a box of given pixel size and a center
    /// expressed in unit-box coordinates (`UnitPoint`).
    pub fn resolve(self, box_width: f32, box_height: f32, center: UnitPoint) -> ResolvedRadii {
        match self {
            Self::Ellipse { rx, ry } => ResolvedRadii {
                rx: rx.max(0.0),
                ry: ry.max(0.0),
            },
            Self::Percent { rx_pct, ry_pct } => ResolvedRadii {
                rx: (box_width * rx_pct).max(0.0),
                ry: (box_height * ry_pct).max(0.0),
            },
            Self::ClosestSide => {
                let cx = center.x * box_width;
                let cy = center.y * box_height;
                let rx = cx.min(box_width - cx).max(0.0);
                let ry = cy.min(box_height - cy).max(0.0);
                ResolvedRadii { rx, ry }
            }
            Self::FarthestSide => {
                let cx = center.x * box_width;
                let cy = center.y * box_height;
                let dx = cx.max(box_width - cx);
                let dy = cy.max(box_height - cy);
                ResolvedRadii {
                    rx: dx.max(0.0),
                    ry: dy.max(0.0),
                }
            }
            Self::FarthestCorner => {
                let cx = center.x * box_width;
                let cy = center.y * box_height;
                let dx = cx.max(box_width - cx);
                let dy = cy.max(box_height - cy);
                // For the farthest-side ellipse `dx`/`dy` are exactly the
                // farthest x and y distances. The farthest corner sits at
                // `(dx, dy)` from the centre. Scaling that ellipse by √2 lets
                // it pass through the corner while preserving aspect ratio.
                let scale = std::f32::consts::SQRT_2;
                ResolvedRadii {
                    rx: (dx * scale).max(0.0),
                    ry: (dy * scale).max(0.0),
                }
            }
        }
    }
}

/// Paint that fills a region: a solid color or a gradient.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    /// A flat color fill.
    Solid(Color),
    /// CSS-style linear gradient. `angle_radians` follows CSS convention:
    /// `0` points up (top of the box), increasing rotates clockwise.
    LinearGradient {
        /// Angle of the gradient axis, in radians (CSS convention).
        angle_radians: f32,
        /// Color stops along the axis, ordered by `offset` ascending.
        stops: Vec<GradientStop>,
    },
    /// CSS-style radial gradient.
    RadialGradient {
        /// Center of the gradient inside the box, in unit-box coordinates.
        center: UnitPoint,
        /// Sizing rule for the gradient ellipse.
        size: RadialSize,
        /// Color stops radiating outward, ordered by `offset` ascending.
        stops: Vec<GradientStop>,
    },
}

impl Paint {
    /// Create a solid-color paint.
    #[inline]
    pub const fn solid(color: Color) -> Self {
        Self::Solid(color)
    }

    /// Create a linear gradient at the given CSS angle (degrees) with
    /// the given stops. Stops are sorted ascending by `offset`.
    pub fn linear(angle_degrees: f32, stops: impl IntoIterator<Item = GradientStop>) -> Self {
        let mut stops: Vec<GradientStop> = stops.into_iter().collect();
        stops.sort_by(|a, b| {
            a.offset
                .partial_cmp(&b.offset)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Self::LinearGradient {
            angle_radians: angle_degrees.to_radians(),
            stops,
        }
    }

    /// Create a radial gradient with explicit ellipse radii.
    pub fn radial_ellipse(
        center: UnitPoint,
        rx: f32,
        ry: f32,
        stops: impl IntoIterator<Item = GradientStop>,
    ) -> Self {
        Self::radial(center, RadialSize::Ellipse { rx, ry }, stops)
    }

    /// Create a radial gradient with the given sizing rule.
    pub fn radial(
        center: UnitPoint,
        size: RadialSize,
        stops: impl IntoIterator<Item = GradientStop>,
    ) -> Self {
        let mut stops: Vec<GradientStop> = stops.into_iter().collect();
        stops.sort_by(|a, b| {
            a.offset
                .partial_cmp(&b.offset)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Self::RadialGradient {
            center,
            size,
            stops,
        }
    }

    /// Returns true if the paint produces no visible output.
    pub fn is_transparent(&self) -> bool {
        match self {
            Self::Solid(c) => c.is_transparent(),
            Self::LinearGradient { stops, .. } | Self::RadialGradient { stops, .. } => {
                stops.is_empty() || stops.iter().all(|s| s.color.is_transparent())
            }
        }
    }

    /// Returns true if this paint is a solid color.
    #[inline]
    pub fn is_solid(&self) -> bool {
        matches!(self, Self::Solid(_))
    }

    /// Returns the underlying solid color if this is a `Solid` paint.
    #[inline]
    pub fn as_solid(&self) -> Option<Color> {
        match self {
            Self::Solid(c) => Some(*c),
            _ => None,
        }
    }

    /// Multiply every color's alpha by `factor` ∈ \[0, 1\].
    pub fn with_alpha_factor(&self, factor: f32) -> Self {
        match self {
            Self::Solid(c) => Self::Solid(c.with_alpha_factor(factor)),
            Self::LinearGradient {
                angle_radians,
                stops,
            } => Self::LinearGradient {
                angle_radians: *angle_radians,
                stops: stops
                    .iter()
                    .map(|s| GradientStop::new(s.offset, s.color.with_alpha_factor(factor)))
                    .collect(),
            },
            Self::RadialGradient {
                center,
                size,
                stops,
            } => Self::RadialGradient {
                center: *center,
                size: *size,
                stops: stops
                    .iter()
                    .map(|s| GradientStop::new(s.offset, s.color.with_alpha_factor(factor)))
                    .collect(),
            },
        }
    }

    /// Sample the paint at `t` ∈ \[0, 1\]. For solid paints `t` is ignored.
    /// For gradients this interpolates between adjacent stops.
    pub fn sample(&self, t: f32) -> Color {
        match self {
            Self::Solid(c) => *c,
            Self::LinearGradient { stops, .. } | Self::RadialGradient { stops, .. } => {
                sample_stops(stops, t)
            }
        }
    }
}

impl From<Color> for Paint {
    #[inline]
    fn from(c: Color) -> Self {
        Self::Solid(c)
    }
}

/// Sample a stop list at `t`, clamping to the endpoints. Empty stop lists
/// resolve to fully-transparent black.
pub(crate) fn sample_stops(stops: &[GradientStop], t: f32) -> Color {
    if stops.is_empty() {
        return Color::TRANSPARENT;
    }
    if stops.len() == 1 {
        return stops[0].color;
    }
    let t = t.clamp(0.0, 1.0);
    if t <= stops[0].offset {
        return color_for_transparent_stop(stops[0].color, stops[1].color);
    }
    if t >= stops[stops.len() - 1].offset {
        return color_for_transparent_stop(
            stops[stops.len() - 1].color,
            stops[stops.len() - 2].color,
        );
    }
    for window in stops.windows(2) {
        let a = window[0];
        let b = window[1];
        if t >= a.offset && t <= b.offset {
            let span = (b.offset - a.offset).max(f32::EPSILON);
            let local = ((t - a.offset) / span).clamp(0.0, 1.0);
            let a_color = color_for_transparent_stop(a.color, b.color);
            let b_color = color_for_transparent_stop(b.color, a.color);
            if local <= f32::EPSILON {
                return a_color;
            }
            if local >= 1.0 - f32::EPSILON {
                return b_color;
            }
            // Premultiplied lerp: avoids the darker/desaturated midtones that
            // straight-alpha interpolation produces against `Color::TRANSPARENT`
            // (RGB=0). Critical for `[colored_stop -> TRANSPARENT]` and
            // `[TRANSPARENT -> colored_stop]` gradient pairs.
            return a_color.lerp_premultiplied(b_color, local);
        }
    }
    color_for_transparent_stop(stops[stops.len() - 1].color, stops[stops.len() - 2].color)
}

fn color_for_transparent_stop(color: Color, neighbor: Color) -> Color {
    if color.is_transparent() && !neighbor.is_transparent() {
        neighbor.with_alpha(0)
    } else {
        color
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solid_round_trip() {
        let p = Paint::from(Color::RED);
        assert!(p.is_solid());
        assert_eq!(p.as_solid(), Some(Color::RED));
    }

    #[test]
    fn solid_constructors_match() {
        assert_eq!(Paint::solid(Color::BLUE), Paint::from(Color::BLUE));
    }

    #[test]
    fn linear_sorts_stops_ascending() {
        let p = Paint::linear(
            45.0,
            [
                GradientStop::new(1.0, Color::WHITE),
                GradientStop::new(0.0, Color::BLACK),
            ],
        );
        let Paint::LinearGradient { stops, .. } = &p else {
            panic!("expected linear gradient");
        };
        assert_eq!(stops[0].offset, 0.0);
        assert_eq!(stops[1].offset, 1.0);
    }

    #[test]
    fn linear_angle_converted_to_radians() {
        let Paint::LinearGradient { angle_radians, .. } = Paint::linear(180.0, []) else {
            panic!("expected linear gradient");
        };
        assert!((angle_radians - std::f32::consts::PI).abs() < 1e-5);
    }

    #[test]
    fn radial_ellipse_packs_size() {
        let p = Paint::radial_ellipse(
            UnitPoint::CENTER,
            10.0,
            20.0,
            [GradientStop::new(0.0, Color::WHITE)],
        );
        let Paint::RadialGradient { size, .. } = p else {
            panic!("expected radial gradient");
        };
        assert_eq!(size, RadialSize::Ellipse { rx: 10.0, ry: 20.0 });
    }

    #[test]
    fn radial_size_closest_side_centered() {
        let r = RadialSize::ClosestSide.resolve(100.0, 50.0, UnitPoint::CENTER);
        assert_eq!(r.rx, 50.0);
        assert_eq!(r.ry, 25.0);
    }

    #[test]
    fn radial_size_closest_side_offset() {
        let r = RadialSize::ClosestSide.resolve(100.0, 100.0, UnitPoint::new(0.25, 0.5));
        // closest x edge is the left edge at distance 25.
        assert_eq!(r.rx, 25.0);
        assert_eq!(r.ry, 50.0);
    }

    #[test]
    fn radial_size_farthest_side_centered() {
        let r = RadialSize::FarthestSide.resolve(100.0, 50.0, UnitPoint::CENTER);
        assert_eq!(r.rx, 50.0);
        assert_eq!(r.ry, 25.0);
    }

    #[test]
    fn radial_size_farthest_side_offset() {
        let r = RadialSize::FarthestSide.resolve(100.0, 100.0, UnitPoint::new(0.25, 0.25));
        // Farthest x-side is the right edge at distance 75, same vertically.
        assert_eq!(r.rx, 75.0);
        assert_eq!(r.ry, 75.0);
    }

    #[test]
    fn radial_size_farthest_corner_passes_through_farthest_corner() {
        // Centre (0.25, 0.25): farthest corner is bottom-right at (75, 75).
        // Farthest-side ellipse has rx=ry=75; scaling by √2 keeps the aspect
        // and makes the ellipse pass through (75, 75).
        let r = RadialSize::FarthestCorner.resolve(100.0, 100.0, UnitPoint::new(0.25, 0.25));
        let expected = 75.0 * std::f32::consts::SQRT_2;
        assert!((r.rx - expected).abs() < 1e-4);
        assert!((r.ry - expected).abs() < 1e-4);
        // Verify the ellipse equation (dx/rx)² + (dy/ry)² = 1 at the corner.
        let t_sq = (75.0_f32 / r.rx).powi(2) + (75.0_f32 / r.ry).powi(2);
        assert!((t_sq - 1.0).abs() < 1e-5);
    }

    #[test]
    fn radial_size_farthest_corner_preserves_aspect() {
        // 200x100 centred: farthest-side ellipse rx=100, ry=50 (aspect 2:1).
        // Farthest-corner ellipse: rx=100√2, ry=50√2 — same aspect 2:1.
        let r = RadialSize::FarthestCorner.resolve(200.0, 100.0, UnitPoint::CENTER);
        let aspect = r.rx / r.ry;
        assert!((aspect - 2.0).abs() < 1e-4);
        // The ellipse should pass through the farthest corner (100, 50).
        let t_sq = (100.0_f32 / r.rx).powi(2) + (50.0_f32 / r.ry).powi(2);
        assert!((t_sq - 1.0).abs() < 1e-5);
    }

    #[test]
    fn radial_size_percent_scales_with_box() {
        let r = RadialSize::Percent {
            rx_pct: 0.8,
            ry_pct: 0.6,
        }
        .resolve(1500.0, 1000.0, UnitPoint::CENTER);
        assert!((r.rx - 1200.0).abs() < 1e-5);
        assert!((r.ry - 600.0).abs() < 1e-5);
    }

    #[test]
    fn radial_size_percent_scales_with_smaller_box() {
        let r = RadialSize::Percent {
            rx_pct: 0.8,
            ry_pct: 0.6,
        }
        .resolve(800.0, 600.0, UnitPoint::CENTER);
        assert!((r.rx - 640.0).abs() < 1e-5);
        assert!((r.ry - 360.0).abs() < 1e-5);
    }

    #[test]
    fn radial_size_percent_clamps_negative_to_zero() {
        let r = RadialSize::Percent {
            rx_pct: -0.5,
            ry_pct: 1.0,
        }
        .resolve(100.0, 100.0, UnitPoint::CENTER);
        assert_eq!(r.rx, 0.0);
        assert_eq!(r.ry, 100.0);
    }

    #[test]
    fn radial_size_explicit_ellipse_clamps_negative() {
        let r = RadialSize::Ellipse { rx: -5.0, ry: 10.0 }.resolve(100.0, 100.0, UnitPoint::CENTER);
        assert_eq!(r.rx, 0.0);
        assert_eq!(r.ry, 10.0);
    }

    #[test]
    fn solid_is_transparent_iff_color_is() {
        assert!(Paint::Solid(Color::TRANSPARENT).is_transparent());
        assert!(!Paint::Solid(Color::WHITE).is_transparent());
    }

    #[test]
    fn gradient_with_no_stops_is_transparent() {
        assert!(Paint::linear(0.0, []).is_transparent());
        assert!(Paint::radial(UnitPoint::CENTER, RadialSize::ClosestSide, []).is_transparent());
    }

    #[test]
    fn gradient_with_all_transparent_stops_is_transparent() {
        let p = Paint::linear(
            0.0,
            [
                GradientStop::new(0.0, Color::TRANSPARENT),
                GradientStop::new(1.0, Color::TRANSPARENT),
            ],
        );
        assert!(p.is_transparent());
    }

    #[test]
    fn sample_solid_returns_color() {
        let p = Paint::Solid(Color::RED);
        assert_eq!(p.sample(0.5), Color::RED);
    }

    #[test]
    fn sample_clamps_below_zero_and_above_one() {
        let p = Paint::linear(
            0.0,
            [
                GradientStop::new(0.0, Color::BLACK),
                GradientStop::new(1.0, Color::WHITE),
            ],
        );
        assert_eq!(p.sample(-1.0), Color::BLACK);
        assert_eq!(p.sample(2.0), Color::WHITE);
    }

    #[test]
    fn sample_interpolates_between_stops() {
        let p = Paint::linear(
            0.0,
            [
                GradientStop::new(0.0, Color::BLACK),
                GradientStop::new(1.0, Color::WHITE),
            ],
        );
        let mid = p.sample(0.5);
        assert!(mid.r > 100 && mid.r < 200);
    }

    #[test]
    fn sample_transparent_gradient_preserves_visible_stop_rgb() {
        let accent = Color::rgba(137, 180, 250, 36);
        let p = Paint::radial(
            UnitPoint::CENTER,
            RadialSize::Percent {
                rx_pct: 0.55,
                ry_pct: 0.55,
            },
            [
                GradientStop::new(0.0, accent),
                GradientStop::new(0.7, Color::TRANSPARENT),
            ],
        );

        let mid = p.sample(0.35);
        assert!((mid.r as i32 - accent.r as i32).abs() <= 2);
        assert!((mid.g as i32 - accent.g as i32).abs() <= 2);
        assert!((mid.b as i32 - accent.b as i32).abs() <= 2);
        assert_eq!(mid.a, 18);
    }

    #[test]
    fn sample_trailing_transparent_stop_preserves_neighbor_rgb() {
        let accent = Color::rgba(137, 180, 250, 36);
        let p = Paint::radial(
            UnitPoint::CENTER,
            RadialSize::Percent {
                rx_pct: 0.55,
                ry_pct: 0.55,
            },
            [
                GradientStop::new(0.0, accent),
                GradientStop::new(0.7, Color::TRANSPARENT),
            ],
        );

        let at_stop = p.sample(0.7);
        let past_stop = p.sample(1.0);
        assert_eq!(at_stop, accent.with_alpha(0));
        assert_eq!(past_stop, accent.with_alpha(0));
    }

    #[test]
    fn sample_leading_transparent_stop_preserves_neighbor_rgb() {
        let background = Color::rgb(7, 11, 18);
        let p = Paint::linear(
            90.0,
            [
                GradientStop::new(0.0, Color::TRANSPARENT),
                GradientStop::new(0.4, background.with_alpha(180)),
            ],
        );

        let at_stop = p.sample(0.0);
        let below_stop = p.sample(-1.0);
        assert_eq!(at_stop, background.with_alpha(0));
        assert_eq!(below_stop, background.with_alpha(0));
    }

    #[test]
    fn sample_with_no_stops_returns_transparent() {
        let p = Paint::linear(0.0, []);
        assert_eq!(p.sample(0.5), Color::TRANSPARENT);
    }

    #[test]
    fn sample_with_single_stop_returns_that_stop() {
        let p = Paint::linear(0.0, [GradientStop::new(0.5, Color::RED)]);
        assert_eq!(p.sample(0.0), Color::RED);
        assert_eq!(p.sample(0.5), Color::RED);
        assert_eq!(p.sample(1.0), Color::RED);
    }

    #[test]
    fn with_alpha_factor_propagates_to_stops() {
        let p = Paint::linear(
            0.0,
            [
                GradientStop::new(0.0, Color::rgba(255, 0, 0, 200)),
                GradientStop::new(1.0, Color::rgba(0, 0, 255, 200)),
            ],
        );
        let half = p.with_alpha_factor(0.5);
        let Paint::LinearGradient { stops, .. } = half else {
            panic!("expected linear gradient");
        };
        assert_eq!(stops[0].color.a, 100);
        assert_eq!(stops[1].color.a, 100);
    }

    #[test]
    fn with_alpha_factor_applies_to_solid() {
        let p = Paint::Solid(Color::rgba(255, 0, 0, 200)).with_alpha_factor(0.5);
        assert_eq!(p.as_solid().unwrap().a, 100);
    }

    #[test]
    fn with_alpha_factor_applies_to_radial() {
        let p = Paint::radial_ellipse(
            UnitPoint::CENTER,
            10.0,
            10.0,
            [GradientStop::new(0.5, Color::rgba(0, 255, 0, 200))],
        )
        .with_alpha_factor(0.25);
        let Paint::RadialGradient { stops, .. } = p else {
            panic!("expected radial gradient");
        };
        assert_eq!(stops[0].color.a, 50);
    }

    #[test]
    fn unit_point_constants_are_at_corners() {
        assert_eq!(UnitPoint::TOP_LEFT.x, 0.0);
        assert_eq!(UnitPoint::TOP_LEFT.y, 0.0);
        assert_eq!(UnitPoint::TOP_RIGHT.x, 1.0);
        assert_eq!(UnitPoint::BOTTOM_LEFT.y, 1.0);
        assert_eq!(UnitPoint::BOTTOM_RIGHT.x, 1.0);
        assert_eq!(UnitPoint::BOTTOM_RIGHT.y, 1.0);
        assert_eq!(UnitPoint::CENTER.x, 0.5);
    }
}
