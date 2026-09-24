//! Pure callout geometry: the rounded-rect-with-beak silhouette an overlay
//! can opt into to point at its anchor.
//!
//! Dependency-free of rendering/element types (plain geometry over
//! `crate::layout`) so it is unit-tested top-to-bottom. The beak is always
//! perpendicular to its edge (locked decision: slide-and-clamp, no skew).

use crate::layout::{CornerRadii, Point, Rect};
use crate::render::{PathCommand, RenderContext};
use crate::style::{Color, Shadow, Stroke};

use super::types::Placement;

/// Opt-in styling for a kui overlay drawn as a "callout": a rounded-rect
/// background with a triangular notch ("beak") pointing at the anchor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalloutStyle {
    /// Panel fill (theme surface).
    pub fill: Color,
    /// Panel border (typically 1px theme border).
    pub border: Stroke,
    /// Outer corner radius, shared by fill and border for one silhouette.
    pub corner_radius: f32,
    /// Drop shadow of the silhouette.
    pub shadow: Shadow,
    /// Beak geometry.
    pub arrow: ArrowSpec,
}

/// Triangular-beak geometry, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrowSpec {
    /// Beak base length along the edge.
    pub base_width: f32,
    /// Beak protrusion from the edge out to the tip.
    pub height: f32,
    /// Minimum gap from a rounded corner to the beak base.
    pub edge_inset: f32,
}

/// Which frame edge carries the beak — the edge facing the anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeakSide {
    /// Overlay above the anchor: beak on the frame's bottom edge.
    Bottom,
    /// Overlay below the anchor: beak on the frame's top edge.
    Top,
    /// Overlay right of the anchor: beak on the frame's left edge.
    Left,
    /// Overlay left of the anchor: beak on the frame's right edge.
    Right,
}

/// Beak edge for a resolved placement. `Point` ⇒ `None` (plain rounded rect).
pub fn beak_side_for(p: Placement) -> Option<BeakSide> {
    match p {
        Placement::Top | Placement::TopStart | Placement::TopEnd => Some(BeakSide::Bottom),
        Placement::Bottom | Placement::BottomStart | Placement::BottomEnd => Some(BeakSide::Top),
        Placement::Left | Placement::LeftStart | Placement::LeftEnd => Some(BeakSide::Right),
        Placement::Right | Placement::RightStart | Placement::RightEnd => Some(BeakSide::Left),
        Placement::Point(_) => None,
    }
}

/// Perpendicular slide-and-clamp.
///
/// Returns the beak base-center along the active axis (x for Bottom/Top, y for
/// Left/Right), clamped to the rounded-corner-safe span. `half = base_width/2`;
/// `safe_lo = edge_start + corner_radius + edge_inset + half`;
/// `safe_hi = edge_end - corner_radius - edge_inset - half`; if
/// `safe_lo > safe_hi` clamp into `[edge_start+half, edge_end-half]`.
pub fn beak_base_offset(
    frame: Rect,
    anchor: Rect,
    side: BeakSide,
    arrow: ArrowSpec,
    corner_radius: f32,
) -> f32 {
    let (edge_start, edge_end, anchor_center) = match side {
        BeakSide::Bottom | BeakSide::Top => (frame.left(), frame.right(), anchor.center().x),
        BeakSide::Left | BeakSide::Right => (frame.top(), frame.bottom(), anchor.center().y),
    };
    let half = arrow.base_width / 2.0;
    let safe_lo = edge_start + corner_radius + arrow.edge_inset + half;
    let safe_hi = edge_end - corner_radius - arrow.edge_inset - half;
    if safe_lo > safe_hi {
        let lo = edge_start + half;
        let hi = edge_end - half;
        if lo <= hi {
            anchor_center.clamp(lo, hi)
        } else {
            (edge_start + edge_end) / 2.0
        }
    } else {
        anchor_center.clamp(safe_lo, safe_hi)
    }
}

/// Closed silhouette: a rounded rect whose `side` edge is interrupted at
/// `[base_offset-half, base_offset+half]` to insert base_near → tip → base_far.
///
/// Tip = base_offset projected out by `arrow.height`, perpendicular. Corners
/// are `QuadTo` beziers sharing `radii`; path starts with `MoveTo`, ends `Close`.
#[allow(clippy::many_single_char_names)]
pub fn callout_outline(
    frame: Rect,
    side: BeakSide,
    base_offset: f32,
    arrow: ArrowSpec,
    radii: CornerRadii,
) -> Vec<PathCommand> {
    let max_r = (frame.width().min(frame.height()) / 2.0).max(0.0);
    let tl = radii.top_left.clamp(0.0, max_r);
    let tr = radii.top_right.clamp(0.0, max_r);
    let br = radii.bottom_right.clamp(0.0, max_r);
    let bl = radii.bottom_left.clamp(0.0, max_r);
    let (l, t, r, b) = (frame.left(), frame.top(), frame.right(), frame.bottom());
    let half = arrow.base_width / 2.0;
    let h = arrow.height;
    let mut out: Vec<PathCommand> = Vec::with_capacity(13);
    out.push(PathCommand::MoveTo(Point::new(l + tl, t)));
    if matches!(side, BeakSide::Top) {
        out.push(PathCommand::LineTo(Point::new(base_offset - half, t)));
        out.push(PathCommand::LineTo(Point::new(base_offset, t - h)));
        out.push(PathCommand::LineTo(Point::new(base_offset + half, t)));
    }
    out.push(PathCommand::LineTo(Point::new(r - tr, t)));
    out.push(PathCommand::QuadTo(Point::new(r, t), Point::new(r, t + tr)));
    if matches!(side, BeakSide::Right) {
        out.push(PathCommand::LineTo(Point::new(r, base_offset - half)));
        out.push(PathCommand::LineTo(Point::new(r + h, base_offset)));
        out.push(PathCommand::LineTo(Point::new(r, base_offset + half)));
    }
    out.push(PathCommand::LineTo(Point::new(r, b - br)));
    out.push(PathCommand::QuadTo(Point::new(r, b), Point::new(r - br, b)));
    if matches!(side, BeakSide::Bottom) {
        out.push(PathCommand::LineTo(Point::new(base_offset + half, b)));
        out.push(PathCommand::LineTo(Point::new(base_offset, b + h)));
        out.push(PathCommand::LineTo(Point::new(base_offset - half, b)));
    }
    out.push(PathCommand::LineTo(Point::new(l + bl, b)));
    out.push(PathCommand::QuadTo(Point::new(l, b), Point::new(l, b - bl)));
    if matches!(side, BeakSide::Left) {
        out.push(PathCommand::LineTo(Point::new(l, base_offset + half)));
        out.push(PathCommand::LineTo(Point::new(l - h, base_offset)));
        out.push(PathCommand::LineTo(Point::new(l, base_offset - half)));
    }
    out.push(PathCommand::LineTo(Point::new(l, t + tl)));
    out.push(PathCommand::QuadTo(Point::new(l, t), Point::new(l + tl, t)));
    out.push(PathCommand::Close);
    out
}

/// Paint an overlay's callout background — a rounded-rect silhouette
/// (fill + border + drop shadow) with a perpendicular beak pointing at the
/// anchor.
///
/// `frame` is the ANIMATED drawn rect; `placement` is the resolved
/// (post-flip) placement. `Placement::Point` ⇒ plain rounded rect (no beak).
/// Draw order: body shadow, then outline (shadow sits behind the fill); the
/// content subtree is drawn by the layer afterward.
pub fn paint_callout(
    ctx: &mut RenderContext,
    frame: Rect,
    anchor: Rect,
    placement: Placement,
    style: &CalloutStyle,
) {
    let radii = CornerRadii::all(style.corner_radius);
    ctx.draw_silhouette_shadow(frame, radii, style.shadow);
    let outline = match beak_side_for(placement) {
        Some(side) => {
            let base = beak_base_offset(frame, anchor, side, style.arrow, style.corner_radius);
            callout_outline(frame, side, base, style.arrow, radii)
        }
        None => callout_outline_plain(frame, radii),
    };
    ctx.fill_path(&outline, Some(style.fill), Some(style.border));
}

/// Closed rounded-rect outline with no beak (for `Placement::Point`).
///
/// Shares the `QuadTo` corners of [`callout_outline`].
#[allow(clippy::many_single_char_names)]
fn callout_outline_plain(frame: Rect, radii: CornerRadii) -> Vec<PathCommand> {
    let max_r = (frame.width().min(frame.height()) / 2.0).max(0.0);
    let tl = radii.top_left.clamp(0.0, max_r);
    let tr = radii.top_right.clamp(0.0, max_r);
    let br = radii.bottom_right.clamp(0.0, max_r);
    let bl = radii.bottom_left.clamp(0.0, max_r);
    let (l, t, r, b) = (frame.left(), frame.top(), frame.right(), frame.bottom());
    vec![
        PathCommand::MoveTo(Point::new(l + tl, t)),
        PathCommand::LineTo(Point::new(r - tr, t)),
        PathCommand::QuadTo(Point::new(r, t), Point::new(r, t + tr)),
        PathCommand::LineTo(Point::new(r, b - br)),
        PathCommand::QuadTo(Point::new(r, b), Point::new(r - br, b)),
        PathCommand::LineTo(Point::new(l + bl, b)),
        PathCommand::QuadTo(Point::new(l, b), Point::new(l, b - bl)),
        PathCommand::LineTo(Point::new(l, t + tl)),
        PathCommand::QuadTo(Point::new(l, t), Point::new(l + tl, t)),
        PathCommand::Close,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beak_side_for_maps_every_placement() {
        assert_eq!(beak_side_for(Placement::Top), Some(BeakSide::Bottom));
        assert_eq!(beak_side_for(Placement::TopStart), Some(BeakSide::Bottom));
        assert_eq!(beak_side_for(Placement::TopEnd), Some(BeakSide::Bottom));
        assert_eq!(beak_side_for(Placement::Bottom), Some(BeakSide::Top));
        assert_eq!(beak_side_for(Placement::BottomStart), Some(BeakSide::Top));
        assert_eq!(beak_side_for(Placement::BottomEnd), Some(BeakSide::Top));
        assert_eq!(beak_side_for(Placement::Left), Some(BeakSide::Right));
        assert_eq!(beak_side_for(Placement::LeftStart), Some(BeakSide::Right));
        assert_eq!(beak_side_for(Placement::LeftEnd), Some(BeakSide::Right));
        assert_eq!(beak_side_for(Placement::Right), Some(BeakSide::Left));
        assert_eq!(beak_side_for(Placement::RightStart), Some(BeakSide::Left));
        assert_eq!(beak_side_for(Placement::RightEnd), Some(BeakSide::Left));
        assert_eq!(beak_side_for(Placement::Point(Point::new(1.0, 2.0))), None);
    }

    const EPS: f32 = 1e-4;
    fn arrow() -> ArrowSpec {
        ArrowSpec {
            base_width: 16.0,
            height: 8.0,
            edge_inset: 10.0,
        }
    }

    #[test]
    fn base_offset_centers_under_anchor_on_bottom_edge() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let anchor = Rect::from_xywh(190.0, 180.0, 20.0, 20.0); // center x = 200
        let off = beak_base_offset(frame, anchor, BeakSide::Bottom, arrow(), 10.0);
        assert!((off - 200.0).abs() < EPS, "expected 200.0, got {off}");
    }
    #[test]
    fn base_offset_clamps_to_safe_lo_when_anchor_far_left() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let anchor = Rect::from_xywh(-510.0, 180.0, 20.0, 20.0); // center x = -500
        let off = beak_base_offset(frame, anchor, BeakSide::Bottom, arrow(), 10.0);
        assert!((off - 128.0).abs() < EPS, "safe_lo 128.0, got {off}"); // 100+10+10+8
    }
    #[test]
    fn base_offset_clamps_to_safe_hi_when_anchor_far_right() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let anchor = Rect::from_xywh(4990.0, 180.0, 20.0, 20.0); // center x = 5000
        let off = beak_base_offset(frame, anchor, BeakSide::Bottom, arrow(), 10.0);
        assert!((off - 272.0).abs() < EPS, "safe_hi 272.0, got {off}"); // 300-10-10-8
    }
    #[test]
    fn base_offset_centers_when_frame_too_narrow() {
        let frame = Rect::from_xywh(100.0, 50.0, 30.0, 120.0);
        let anchor = Rect::from_xywh(400.0, 180.0, 20.0, 20.0); // center x = 410
        let off = beak_base_offset(frame, anchor, BeakSide::Bottom, arrow(), 10.0);
        assert!((off - 122.0).abs() < EPS, "fallback hi 122.0, got {off}"); // [108,122]
    }
    #[test]
    fn base_offset_uses_y_axis_on_left_side() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let anchor = Rect::from_xywh(80.0, 100.0, 20.0, 20.0); // center y = 110
        let off = beak_base_offset(frame, anchor, BeakSide::Left, arrow(), 10.0);
        assert!((off - 110.0).abs() < EPS, "expected 110.0, got {off}"); // [78,142]
    }
    #[test]
    fn base_offset_clamps_y_to_safe_hi_on_right_side() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let anchor = Rect::from_xywh(310.0, 900.0, 20.0, 20.0); // center y = 910
        let off = beak_base_offset(frame, anchor, BeakSide::Right, arrow(), 10.0);
        assert!((off - 142.0).abs() < EPS, "safe_hi 142.0, got {off}"); // 170-10-10-8
    }

    fn cmd_to(cmd: &PathCommand) -> Option<Point> {
        match *cmd {
            PathCommand::MoveTo(p)
            | PathCommand::LineTo(p)
            | PathCommand::QuadTo(_, p)
            | PathCommand::CubicTo(_, _, p) => Some(p),
            PathCommand::Close => None,
        }
    }
    fn has_point(cmds: &[PathCommand], t: Point) -> bool {
        cmds.iter()
            .any(|c| cmd_to(c).is_some_and(|p| (p.x - t.x).abs() < EPS && (p.y - t.y).abs() < EPS))
    }

    #[test]
    fn outline_is_closed_and_starts_with_moveto() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let cmds = callout_outline(
            frame,
            BeakSide::Bottom,
            200.0,
            arrow(),
            CornerRadii::all(10.0),
        );
        assert!(matches!(cmds.first(), Some(PathCommand::MoveTo(_))));
        assert!(matches!(cmds.last(), Some(PathCommand::Close)));
    }
    #[test]
    fn outline_has_corner_curves() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let cmds = callout_outline(
            frame,
            BeakSide::Bottom,
            200.0,
            arrow(),
            CornerRadii::all(10.0),
        );
        assert_eq!(
            cmds.iter()
                .filter(|c| matches!(c, PathCommand::QuadTo(_, _)))
                .count(),
            4
        );
    }
    #[test]
    fn outline_inserts_beak_on_bottom_edge() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let a = arrow();
        let half = a.base_width / 2.0;
        let bottom = frame.bottom();
        let cmds = callout_outline(frame, BeakSide::Bottom, 200.0, a, CornerRadii::all(10.0));
        assert!(has_point(&cmds, Point::new(200.0 - half, bottom)));
        assert!(has_point(&cmds, Point::new(200.0 + half, bottom)));
        assert!(has_point(&cmds, Point::new(200.0, bottom + a.height)));
    }
    #[test]
    fn outline_beak_tip_is_perpendicular_on_right_edge() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let a = arrow();
        let half = a.base_width / 2.0;
        let right = frame.right();
        let cmds = callout_outline(frame, BeakSide::Right, 110.0, a, CornerRadii::all(10.0));
        assert!(has_point(&cmds, Point::new(right + a.height, 110.0)));
        assert!(has_point(&cmds, Point::new(right, 110.0 - half)));
        assert!(has_point(&cmds, Point::new(right, 110.0 + half)));
    }
    #[test]
    fn base_offset_handles_frame_narrower_than_beak() {
        // frame width (10) < base_width (16): edge_start+half > edge_end-half,
        // the old code would pass min > max to f32::clamp and panic.
        let frame = Rect::from_xywh(100.0, 50.0, 10.0, 120.0);
        let anchor = Rect::from_xywh(500.0, 180.0, 20.0, 20.0); // far right
        let off = beak_base_offset(frame, anchor, BeakSide::Bottom, arrow(), 10.0);
        // Must NOT panic; must return geometric center = (100+110)/2 = 105
        assert!(
            (off - 105.0).abs() < EPS,
            "expected geometric center 105.0, got {off}"
        );
    }
    #[test]
    fn outline_beak_tip_is_perpendicular_on_top_edge() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let a = arrow();
        let half = a.base_width / 2.0;
        let top = frame.top();
        let cmds = callout_outline(frame, BeakSide::Top, 200.0, a, CornerRadii::all(10.0));
        assert!(has_point(&cmds, Point::new(200.0 - half, top)));
        assert!(has_point(&cmds, Point::new(200.0 + half, top)));
        assert!(has_point(&cmds, Point::new(200.0, top - a.height)));
    }
    #[test]
    fn outline_beak_tip_is_perpendicular_on_left_edge() {
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let a = arrow();
        let half = a.base_width / 2.0;
        let left = frame.left();
        let cmds = callout_outline(frame, BeakSide::Left, 110.0, a, CornerRadii::all(10.0));
        assert!(has_point(&cmds, Point::new(left, 110.0 - half)));
        assert!(has_point(&cmds, Point::new(left, 110.0 + half)));
        assert!(has_point(&cmds, Point::new(left - a.height, 110.0)));
    }
    #[test]
    fn outline_corner_quadto_control_is_corner_vertex() {
        // For BeakSide::Bottom the top-right corner emits QuadTo(ctrl=(r,t), end=(r,t+tr)).
        let frame = Rect::from_xywh(100.0, 50.0, 200.0, 120.0);
        let (r, t) = (frame.right(), frame.top());
        let cmds = callout_outline(
            frame,
            BeakSide::Bottom,
            200.0,
            arrow(),
            CornerRadii::all(10.0),
        );
        let has_tr_corner = cmds.iter().any(|c| {
            if let PathCommand::QuadTo(ctrl, _) = *c {
                (ctrl.x - r).abs() < EPS && (ctrl.y - t).abs() < EPS
            } else {
                false
            }
        });
        assert!(
            has_tr_corner,
            "expected a QuadTo with control point at top-right corner ({r},{t})"
        );
    }

    fn test_callout_style() -> CalloutStyle {
        CalloutStyle {
            fill: Color::rgba(0x11, 0x11, 0x1b, 0xff),
            border: Stroke::new(Color::WHITE, 1.0),
            corner_radius: 10.0,
            shadow: Shadow::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0x73)),
            arrow: ArrowSpec {
                base_width: 16.0,
                height: 8.0,
                edge_inset: 10.0,
            },
        }
    }

    #[test]
    fn paint_callout_with_beak_side_emits_path_and_shadow() {
        use crate::render::{Primitive, RenderContext};
        let style = test_callout_style();
        let frame = Rect::from_xywh(100.0, 40.0, 220.0, 120.0);
        let anchor = Rect::from_xywh(180.0, 170.0, 40.0, 24.0);
        let mut ctx = RenderContext::new();
        paint_callout(&mut ctx, frame, anchor, Placement::Top, &style);
        let primitives = ctx.into_primitives();
        // Must have at least one closed path with the callout fill.
        let has_path = primitives.iter().any(|p| {
            if let Primitive::Path(path) = p {
                path.fill == Some(style.fill)
                    && path.stroke == Some(style.border)
                    && path.is_closed()
            } else {
                false
            }
        });
        assert!(
            has_path,
            "expected a closed fill+stroke Path for callout fill"
        );
        // Must have a body shadow (Shadow or blur Group from draw_silhouette_shadow).
        let has_shadow = primitives
            .iter()
            .any(|p| matches!(p, Primitive::Shadow(_) | Primitive::Group(_)));
        assert!(
            has_shadow,
            "expected a shadow or blur group from draw_silhouette_shadow"
        );
    }

    #[test]
    fn paint_callout_point_placement_emits_plain_rounded_rect() {
        use crate::render::{Primitive, RenderContext};
        let style = test_callout_style();
        let frame = Rect::from_xywh(100.0, 40.0, 220.0, 120.0);
        let anchor = Rect::from_xywh(180.0, 170.0, 40.0, 24.0);
        let mut ctx = RenderContext::new();
        paint_callout(
            &mut ctx,
            frame,
            anchor,
            Placement::Point(Point::ZERO),
            &style,
        );
        let primitives = ctx.into_primitives();
        let has_fill_path = primitives.iter().any(|p| {
            if let Primitive::Path(path) = p {
                path.fill == Some(style.fill) && path.is_closed()
            } else {
                false
            }
        });
        assert!(
            has_fill_path,
            "expected a closed fill Path for plain rounded rect"
        );
        assert!(
            beak_side_for(Placement::Point(Point::ZERO)).is_none(),
            "no beak for Point"
        );
    }
}
