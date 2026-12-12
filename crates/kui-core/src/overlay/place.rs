//! Where a pop-up's panel goes beside its anchor: the pure placement of
//! the pop-up foundation (1.3 P2p, design §3.3).
//!
//! [`place`] takes the anchor's window rect, the panel's measured size,
//! the safe rect, the window's scale and the [`Place`] rules, and gives
//! the panel's top-left corner and the [`Side`] it took. It reads nothing
//! else, writes nothing, never allocates and never measures: a moving
//! anchor only moves the panel. The overlay pass (P2a) calls it at a
//! pop-up's opening and whenever its anchor, size or the window changes.
//!
//! The steps, in order:
//! 1. **Side.** The side chosen last time is kept while the panel fits
//!    there (sticky), else the declared side. If that side has too little
//!    room and the opposite side has enough, the panel flips; if neither
//!    has enough, it takes the side with more room. [`Side::Over`] never
//!    flips, and neither does a [`Place`] with `flip` off.
//! 2. **Main axis.** The panel sits `gap` points past the anchor on that
//!    side.
//! 3. **Cross axis.** Its start, centre or end lines up with the anchor's
//!    ([`Place::align`]).
//! 4. **Shift.** With `shift` on, each axis is clamped into the safe rect
//!    inset by the margin. On the main axis that may overlap the anchor:
//!    a long menu in a short window does, as macOS menus do. A panel
//!    larger than the room keeps its top and left edges inside.
//! 5. **Snap.** The corner is rounded to whole device pixels at the
//!    window's scale, a tie rounding up; a clamped edge snaps inward, so a
//!    panel that fits the room stays inside it on the device grid too.
//!    When the room has less than a device pixel to spare, keeping the
//!    panel inside may take that much off the gap.
//!
//! Sides and alignment are physical (left is left). A right-to-left
//! caller mirrors them: it asks for [`Side::Left`] where a left-to-right
//! one asks for [`Side::Right`], and [`Align::Max`] for [`Align::Min`].

use kui_types::{Align, Point, Rect, Size};

use crate::layout::snap_up;

/// The side of its anchor a panel opens on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Side {
    /// Under the anchor: a menu, a pop-up list, a popover.
    Below,
    /// Over the anchor's top edge.
    Above,
    /// Past the anchor's right edge: a submenu, left to right.
    Right,
    /// Before the anchor's left edge.
    Left,
    /// On top of the anchor: the top of the panel's row `row_y` points
    /// below its top edge meets the anchor's top (`NSPopUpButton`'s mode:
    /// the chosen item sits over the button). To centre a row of another
    /// height on the anchor, fold the difference into `row_y`. It never
    /// flips and reads no gap; with `shift` on, a panel that would run past
    /// the room slides back inside it.
    Over {
        /// How far the row that sits on the anchor is below the panel's
        /// top edge, in points.
        row_y: f32,
    },
}

impl Side {
    /// The side across the anchor: [`Side::Below`] and [`Side::Above`],
    /// [`Side::Right`] and [`Side::Left`]. [`Side::Over`] is its own.
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Below => Self::Above,
            Self::Above => Self::Below,
            Self::Right => Self::Left,
            Self::Left => Self::Right,
            Self::Over { row_y } => Self::Over { row_y },
        }
    }

    /// Whether the panel's main axis runs down the window: below, above
    /// or over the anchor, rather than beside it.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Below | Self::Above | Self::Over { .. })
    }
}

/// The rules a pop-up is placed by (design §4.1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    /// The side it opens on, unless it flips.
    pub side: Side,
    /// How its cross axis lines up with the anchor's: start, centre or
    /// end edges ([`Align::Min`], [`Align::Center`], [`Align::Max`]).
    pub align: Align,
    /// Points between the anchor and the panel on the main axis; negative
    /// overlaps them. [`Side::Over`] reads none.
    pub gap: f32,
    /// The least distance from the panel to the safe rect's edges, in
    /// points: the theme's pop-up margin. Below 0 counts as 0.
    pub margin: f32,
    /// Whether the panel may take the opposite side when its side has too
    /// little room.
    pub flip: bool,
    /// Whether the panel is clamped into the safe rect inset by the margin.
    pub shift: bool,
    /// Whether the panel is measured at least as wide as its anchor (a
    /// combo box's list, a pop-up button's menu). The measure reads it;
    /// [`place`] places whatever size it is given.
    pub match_anchor_width: bool,
}

impl Place {
    /// Opens on `side`, start-aligned, touching the anchor, with no
    /// margin; it flips and shifts, and is measured on its own.
    #[must_use]
    pub const fn new(side: Side) -> Self {
        Self {
            side,
            align: Align::Min,
            gap: 0.0,
            margin: 0.0,
            flip: true,
            shift: true,
            match_anchor_width: false,
        }
    }
}

/// Where a panel goes beside its anchor, and the side it took.
///
/// A panel of `panel`'s size goes beside `anchor` (both in window points),
/// inside `safe` (the window less its title-bar inset) at the window's
/// `scale`, by `place`'s rules, given the side it took last time (`None`
/// at its opening). Gives the panel's top-left corner, on the device grid,
/// and the side it took; pass that side back as `last` next time, so the
/// panel does not flip back and forth, and `None` once the rules change
/// (a re-declared side starts afresh).
///
/// Pure arithmetic on its arguments: it never allocates, measures, reads
/// state or panics. Its inputs are finite (a non-finite one gives a corner
/// of no use, not a panic, and the side it starts from, `last` or else
/// the declared one, which means nothing either); a `scale` that is not
/// finite and positive counts as 1.
#[must_use]
pub fn place(
    anchor: Rect,
    panel: Size,
    safe: Rect,
    scale: f32,
    place: Place,
    last: Option<Side>,
) -> (Point, Side) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let room = Room::new(safe, place.margin);
    let side = choose(anchor, panel, &room, place, last);
    let factor = place.align.to_factor();
    let (x, y) = match side {
        Side::Below => (
            cross(anchor.origin.x, anchor.size.width, panel.width, factor),
            anchor.origin.y + anchor.size.height + place.gap,
        ),
        Side::Above => (
            cross(anchor.origin.x, anchor.size.width, panel.width, factor),
            anchor.origin.y - place.gap - panel.height,
        ),
        Side::Right => (
            anchor.origin.x + anchor.size.width + place.gap,
            cross(anchor.origin.y, anchor.size.height, panel.height, factor),
        ),
        Side::Left => (
            anchor.origin.x - place.gap - panel.width,
            cross(anchor.origin.y, anchor.size.height, panel.height, factor),
        ),
        Side::Over { row_y } => (
            cross(anchor.origin.x, anchor.size.width, panel.width, factor),
            anchor.origin.y - row_y,
        ),
    };
    let corner = if place.shift {
        Point::new(
            clamp_on_grid(x, panel.width, room.left, room.right, scale),
            clamp_on_grid(y, panel.height, room.top, room.bottom, scale),
        )
    } else {
        Point::new(snap_near(x, scale), snap_near(y, scale))
    };
    (corner, side)
}

/// The room a panel may take: the safe rect inset by the margin, as edges.
struct Room {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Room {
    fn new(safe: Rect, margin: f32) -> Self {
        let margin = margin.max(0.0);
        Self {
            left: safe.origin.x + margin,
            top: safe.origin.y + margin,
            right: safe.origin.x + safe.size.width - margin,
            bottom: safe.origin.y + safe.size.height - margin,
        }
    }

    /// The room on `side` of `anchor`, past `gap`, along the main axis.
    fn on(&self, side: Side, anchor: Rect, gap: f32) -> f32 {
        match side {
            Side::Below => self.bottom - (anchor.origin.y + anchor.size.height + gap),
            Side::Above => anchor.origin.y - gap - self.top,
            Side::Right => self.right - (anchor.origin.x + anchor.size.width + gap),
            Side::Left => anchor.origin.x - gap - self.left,
            Side::Over { .. } => f32::INFINITY,
        }
    }
}

/// Step 1: the side the panel takes.
fn choose(anchor: Rect, panel: Size, room: &Room, place: Place, last: Option<Side>) -> Side {
    let declared = place.side;
    if matches!(declared, Side::Over { .. }) || !place.flip {
        return declared;
    }
    // The side taken last time, while it is on the declared side's axis.
    let start = match last {
        Some(side)
            if !matches!(side, Side::Over { .. })
                && side.is_vertical() == declared.is_vertical() =>
        {
            side
        }
        _ => declared,
    };
    let need = if declared.is_vertical() {
        panel.height
    } else {
        panel.width
    };
    let here = room.on(start, anchor, place.gap);
    if here >= need {
        return start;
    }
    let other = start.opposite();
    let there = room.on(other, anchor, place.gap);
    if there >= need || there > here {
        other
    } else {
        start
    }
}

/// Step 3: a panel's start on the cross axis, lining up with the anchor's
/// span at `factor` (0 start, 0.5 centre, 1 end).
fn cross(start: f32, anchor: f32, panel: f32, factor: f32) -> f32 {
    start + (anchor - panel) * factor
}

/// Steps 4 and 5 on one axis: `start` clamped so a panel of `extent` lies
/// in `[low, high]`, then snapped. The bounds snap inward (the first grid
/// line at or after `low`, the last at or before `high - extent`); when no
/// grid line lies between them, the start edge wins. Never panics, a NaN
/// included.
fn clamp_on_grid(start: f32, extent: f32, low: f32, high: f32, scale: f32) -> f32 {
    let least = snap_up(low, scale);
    let most = snap_down(high - extent, scale);
    if least <= most {
        snap_near(start, scale).max(least).min(most)
    } else {
        least
    }
}

/// `value` rounded to the nearest line of the device grid of `scale`, a
/// tie rounding up. Unlike layout's `snap` (ties away from zero), a move by
/// whole device pixels moves the result by exactly as many on either side
/// of zero, so a panel whose anchor scrolls past the window's top or left
/// edge follows it without a pixel's jitter. A product a hair under a tie
/// (float error, a thousandth of a pixel) counts as the tie, as
/// [`snap_up`]'s hair does: a centred panel whose size differs from its
/// anchor's by an odd number of pixels at 1.5x lands on one side of the
/// tie wherever the anchor is. A non-finite value is kept.
fn snap_near(value: f32, scale: f32) -> f32 {
    if value.is_finite() {
        ((value * scale) + 0.5 + 1.0e-3).floor() / scale
    } else {
        value
    }
}

/// `value` rounded down to the device grid of `scale`: the last grid line
/// at or before it. A product a hair under a whole pixel (float error, a
/// thousandth of one) stays on it, as [`snap_up`]'s does.
fn snap_down(value: f32, scale: f32) -> f32 {
    if value.is_finite() {
        ((value * scale) + 1.0e-3).floor() / scale
    } else {
        value
    }
}
