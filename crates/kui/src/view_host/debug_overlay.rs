//! Debug overlay: renders `LayoutOverflowEvent`s as red boxes on top of the
//! normal frame. Gated on `debug_assertions` (auto-on) and `KUI_DEBUG_LAYOUT`
//! (force on/off). A correct layout produces no events, so the overlay draws
//! nothing — auto-on in debug is not noisy.

use std::sync::OnceLock;

use crate::layout::{LayoutOverflowEvent, Point, Rect, Size};
use crate::render::{BoxStyle, RenderContext};
use crate::style::{Color, Stroke};

/// Catppuccin Red — the overlay stroke color.
const OVERLAY_RED: Color = Color::rgb(0xF3, 0x8B, 0xA8);

/// Whether the overlay is enabled this run. `debug_assertions` defaults on;
/// `KUI_DEBUG_LAYOUT=1` forces on, `=0` forces off. Read once (mirrors the
/// `KUI_UPDATE_GOLDEN` precedent in `render/golden.rs`).
pub fn overlay_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| match std::env::var("KUI_DEBUG_LAYOUT").ok().as_deref() {
        Some("1" | "true") => true,
        Some("0" | "false") => false,
        _ => cfg!(debug_assertions),
    })
}

/// Draw a red stroke + corner chip for every overflow event (window-space).
/// Events with `container_origin == Point::ZERO` (heuristic events that don't
/// know their placement) are skipped to avoid mis-drawing.
pub fn draw_overflow_overlay(ctx: &mut RenderContext, events: &[LayoutOverflowEvent]) {
    for e in events {
        // Exact equality is safe: `container_origin` is only ever written by
        // value (`Point::ZERO` is a stored literal, never computed), so no
        // NaN/epsilon drift can occur. A container truly at (0,0) is treated
        // as "placement unknown" — acceptable, as the window root, which is
        // the only thing at the true origin, does not overflow itself.
        if e.container_origin == Point::ZERO {
            continue;
        }
        let container = Rect::new(e.container_origin, e.container_size);
        // 1px red stroke around the container bounds.
        ctx.draw_rect(
            container,
            &BoxStyle::new().stroke(Stroke::new(OVERLAY_RED, 1.0)),
        );
        // Solid chip at the bottom-right corner.
        let chip = Size::new(6.0, 6.0);
        let chip_origin = Point::new(
            container.right() - chip.width,
            container.bottom() - chip.height,
        );
        ctx.draw_rect(
            Rect::new(chip_origin, chip),
            &BoxStyle::new().fill(OVERLAY_RED),
        );
        // Badge text: no simple text-draw API that works without font
        // metrics context — deferred as a follow-up.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LayoutOverflowEvent, Point, Size};
    use crate::render::RenderContext;

    fn overflow_event() -> LayoutOverflowEvent {
        LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::new(12.0, 20.0),
            container_size: Size::new(596.0, 40.0),
            local_origin: Point::new(-68.0, 0.0),
            child_size: Size::new(732.0, 40.0),
        }
    }

    #[test]
    fn draws_nothing_when_no_events() {
        let mut ctx = RenderContext::new();
        let before = ctx.len();
        draw_overflow_overlay(&mut ctx, &[]);
        assert_eq!(ctx.len(), before, "no events => no primitives");
    }

    #[test]
    fn draws_stroke_for_one_event() {
        let mut ctx = RenderContext::new();
        let before = ctx.len();
        draw_overflow_overlay(&mut ctx, std::slice::from_ref(&overflow_event()));
        assert!(ctx.len() > before, "one overflow => at least one primitive");
    }

    #[test]
    fn skips_zero_origin_events() {
        let mut ctx = RenderContext::new();
        let before = ctx.len();
        let zero_origin = LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(-50.0, 0.0),
            child_size: Size::new(200.0, 100.0),
        };
        draw_overflow_overlay(&mut ctx, std::slice::from_ref(&zero_origin));
        assert_eq!(
            ctx.len(),
            before,
            "zero-origin events must be skipped to avoid mis-drawing"
        );
    }

    #[test]
    fn draws_two_primitives_per_event() {
        // Each event produces stroke + chip = 2 primitives.
        let mut ctx = RenderContext::new();
        let before = ctx.len();
        draw_overflow_overlay(&mut ctx, std::slice::from_ref(&overflow_event()));
        assert_eq!(
            ctx.len() - before,
            2,
            "each overflow event => stroke rect + chip rect"
        );
    }
}
