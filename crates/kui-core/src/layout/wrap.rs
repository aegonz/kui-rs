//! [`Wrap`]: children laid out in greedy wrapping lines.
//!
//! Kept separate from [`super::Flex`] so non-wrapping rows and columns pay
//! nothing. Every child is committed strictly once under loose constraints up
//! to the container's inner extent, and placement is stateless (zero heap
//! allocations) because the greedy line breaks under `inner_main` match
//! `measure` identically.

use kui_types::EdgeInsets;

use super::Size;
use super::boxes::{inset_pixels, shrink_constraints};
use super::flex::{Axis, Cross, Main, child_cross};
use super::split::{Shares, device_px};
use crate::node::NodeId;
use crate::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// Children laid out in greedy wrapping lines (Flutter's `Wrap` with CSS
/// `align-content`, per-child [`super::SelfAlign`], [`super::ParentData::BREAK`],
/// and [`EdgeInsets`] padding).
///
/// **Measure.** Incoming constraints are shrunk by `padding` (rounded to whole
/// device pixels). Each child is committed strictly once, loose up to the
/// container's inner main and cross extents. Lines break greedily in whole
/// device pixels when adding a child (plus `gap`) would exceed the inner main
/// limit, or whenever a child carries [`super::ParentData::BREAK`]. The
/// container hugs its widest line and total line thickness plus `line_gap` and
/// `padding`, constrained by its incoming bounds.
///
/// **Place.** Recomputes the exact same line breaks from the container's
/// committed size and children's committed sizes (zero allocations),
/// distributes free cross space across lines with `align_content`, distributes
/// free main space inside each line with `main`, and aligns each child within
/// its line by its effective [`super::SelfAlign`] or `cross`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Wrap {
    /// Primary run axis (`Axis::Row` wraps horizontally; `Axis::Column` wraps vertically).
    pub axis: Axis,
    /// Space between adjacent children on the same line, in logical units (not negative).
    pub gap: f32,
    /// Space between adjacent lines across the run axis, in logical units (not negative).
    pub line_gap: f32,
    /// How children are distributed along each line's main axis.
    pub main: Main,
    /// Default alignment of children across each line's thickness.
    /// `Cross::Stretch` places a child as `Cross::Start`: each child is
    /// committed once, before its line's thickness is known.
    pub cross: Cross,
    /// How lines are distributed across the container's cross axis (CSS `align-content`).
    pub align_content: Main,
    /// Space inside each edge, in logical units (not negative).
    pub padding: EdgeInsets,
}

impl Wrap {
    /// A horizontal wrap: rows of children stacking downward, no gaps or padding.
    #[must_use]
    pub const fn row() -> Self {
        Self {
            axis: Axis::Row,
            gap: 0.0,
            line_gap: 0.0,
            main: Main::Start,
            cross: Cross::Start,
            align_content: Main::Start,
            padding: EdgeInsets::ZERO,
        }
    }

    /// A vertical wrap: columns of children stacking rightward, no gaps or padding.
    #[must_use]
    pub const fn column() -> Self {
        Self {
            axis: Axis::Column,
            ..Self::row()
        }
    }

    /// With `gap` between adjacent children on the same line.
    #[must_use]
    pub const fn gap(self, gap: f32) -> Self {
        Self { gap, ..self }
    }

    /// With `line_gap` between adjacent lines.
    #[must_use]
    pub const fn line_gap(self, line_gap: f32) -> Self {
        Self { line_gap, ..self }
    }

    /// With `main` distribution along each line.
    #[must_use]
    pub const fn main(self, main: Main) -> Self {
        Self { main, ..self }
    }

    /// With `cross` alignment within each line.
    #[must_use]
    pub const fn cross(self, cross: Cross) -> Self {
        Self { cross, ..self }
    }

    /// With `align_content` distribution across lines.
    #[must_use]
    pub const fn align_content(self, align_content: Main) -> Self {
        Self {
            align_content,
            ..self
        }
    }

    /// With `padding` inside each edge.
    #[must_use]
    pub const fn padding(self, padding: EdgeInsets) -> Self {
        Self { padding, ..self }
    }

    /// Whether this wrap aligns baselines along each horizontal line.
    const fn baselines(&self) -> bool {
        matches!(self.cross, Cross::Baseline) && matches!(self.axis, Axis::Row)
    }
}

/// One wrapped line's sibling span and pixel metrics during [`Wrap::place`].
struct LineSpan {
    first: NodeId,
    next: Option<NodeId>,
    count: u64,
    used_main: u64,
    thickness: u64,
    above: u64,
}

/// Split `free` pixels among `count` items according to `dist`, returning
/// `(lead_before_first, between_shares, per_gap_weight)`.
fn distribute(dist: Main, free: u64, count: u64) -> (u64, Shares, u64) {
    if count == 0 {
        return (0, Shares::NONE, 0);
    }
    match dist {
        Main::Start => (0, Shares::NONE, 0),
        Main::End => (free, Shares::NONE, 0),
        Main::Center => (free - free / 2, Shares::NONE, 0),
        Main::SpaceBetween => (0, Shares::equal(free, count - 1), 1),
        Main::SpaceEvenly => {
            let mut shares = Shares::equal(free, count + 1);
            (shares.next(1), shares, 1)
        }
        Main::SpaceAround => {
            let ends = |slot: u64| if slot == 0 || slot == count { 1 } else { 2 };
            let mut shares = Shares::new(free, 2 * count, || (0..=count).map(ends));
            (shares.next(1), shares, 2)
        }
    }
}

/// Scan the next greedy line starting at `start` during [`Wrap::place`].
fn next_line<const LINE: bool>(
    cx: &PlaceCx<'_>,
    start: Option<NodeId>,
    axis: Axis,
    cross: Cross,
    inner_main: u64,
    gap: u64,
    scale: f32,
) -> Option<LineSpan> {
    let first = start?;
    let mut cur = Some(first);
    let (mut count, mut used_main, mut line_main, mut max_cross) = (0_u64, 0_u64, 0_u64, 0_u64);
    let (mut above, mut below) = (0_u64, 0_u64);

    while let Some(child) = cur {
        let data = cx.parent_data(child);
        let size = cx.child_size(child);
        let cm = device_px(axis.main(size), scale);
        let cc = device_px(axis.cross(size), scale);
        let breaks = count > 0
            && (data.is_break() || line_main.saturating_add(gap).saturating_add(cm) > inner_main);
        if breaks {
            break;
        }
        if count > 0 {
            line_main = line_main.saturating_add(gap);
        }
        line_main = line_main.saturating_add(cm);
        used_main = used_main.saturating_add(cm);
        max_cross = max_cross.max(cc);
        if LINE && child_cross(cross, data.align, axis) == Cross::Baseline {
            let h = device_px(size.height, scale);
            let up = cx.baseline(child).map_or(h, |y| device_px(y, scale).min(h));
            above = above.max(up);
            below = below.max(h - up);
        }
        count += 1;
        cur = cx.next_sibling(child);
    }

    let thickness = if LINE {
        max_cross.max(above + below)
    } else {
        max_cross
    };
    Some(LineSpan {
        first,
        next: cur,
        count,
        used_main,
        thickness,
        above,
    })
}

impl Body for Wrap {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.baselines() {
            self.measure_as::<true>(cx)
        } else {
            self.measure_as::<false>(cx)
        }
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if self.baselines() {
            self.place_as::<true>(cx);
        } else {
            self.place_as::<false>(cx);
        }
    }
}

impl Wrap {
    fn measure_as<const LINE: bool>(&self, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale, axis) = (cx.constraints(), cx.scale(), self.axis);
        let (inner, pad_main, pad_cross, pad_top) = if self.padding.is_zero() {
            (c, 0, 0, 0)
        } else {
            let [left, top, right, bottom] = inset_pixels(self.padding, scale);
            let (pad_x, pad_y) = (left + right, top + bottom);
            let inner = shrink_constraints(c, pad_x, pad_y, scale);
            let (pad_main, pad_cross) = match axis {
                Axis::Row => (pad_x, pad_y),
                Axis::Column => (pad_y, pad_x),
            };
            (inner, pad_main, pad_cross, top)
        };
        let main_max = axis.main(inner.max);
        let cross_max = axis.cross(inner.max);
        let main_limit = if main_max.is_finite() {
            device_px(main_max, scale)
        } else {
            u64::MAX
        };
        let gap = device_px(self.gap, scale);
        let line_gap = device_px(self.line_gap, scale);
        let child_c = axis.constraints((0.0, main_max), (0.0, cross_max));

        let (mut line_count, mut line_main, mut line_cross) = (0_u64, 0_u64, 0_u64);
        let (mut line_above, mut line_below) = (0_u64, 0_u64);
        let (mut lines, mut widest_main, mut total_cross) = (0_u64, 0_u64, 0_u64);
        let mut first_line_above: Option<u64> = None;

        let close_line = |lines: &mut u64,
                          widest_main: &mut u64,
                          total_cross: &mut u64,
                          first_line_above: &mut Option<u64>,
                          line_main: u64,
                          line_cross: u64,
                          line_above: u64,
                          line_below: u64| {
            let thickness = if LINE {
                line_cross.max(line_above + line_below)
            } else {
                line_cross
            };
            *widest_main = (*widest_main).max(line_main);
            if *lines > 0 {
                *total_cross = total_cross.saturating_add(line_gap);
            } else if LINE {
                *first_line_above = Some(line_above);
            }
            *total_cross = total_cross.saturating_add(thickness);
            *lines += 1;
        };

        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            let size = cx.measure(child, child_c);
            let cm = device_px(axis.main(size), scale);
            let cc = device_px(axis.cross(size), scale);
            let breaks = line_count > 0
                && (data.is_break()
                    || line_main.saturating_add(gap).saturating_add(cm) > main_limit);
            if breaks {
                close_line(
                    &mut lines,
                    &mut widest_main,
                    &mut total_cross,
                    &mut first_line_above,
                    line_main,
                    line_cross,
                    line_above,
                    line_below,
                );
                line_count = 0;
                line_main = 0;
                line_cross = 0;
                line_above = 0;
                line_below = 0;
            }
            if line_count > 0 {
                line_main = line_main.saturating_add(gap);
            }
            line_main = line_main.saturating_add(cm);
            line_cross = line_cross.max(cc);
            if LINE && child_cross(self.cross, data.align, axis) == Cross::Baseline {
                let h = device_px(size.height, scale);
                let up = cx.baseline(child).map_or(h, |y| device_px(y, scale).min(h));
                line_above = line_above.max(up);
                line_below = line_below.max(h - up);
            }
            line_count += 1;
        }
        if line_count > 0 {
            close_line(
                &mut lines,
                &mut widest_main,
                &mut total_cross,
                &mut first_line_above,
                line_main,
                line_cross,
                line_above,
                line_below,
            );
        }

        if LINE && let Some(above) = first_line_above {
            cx.set_baseline((pad_top + above) as f32 / scale);
        }
        let outer_main = widest_main.saturating_add(pad_main) as f32 / scale;
        let outer_cross = total_cross.saturating_add(pad_cross) as f32 / scale;
        c.constrain(axis.size(outer_main, outer_cross))
    }

    fn place_as<const LINE: bool>(&self, cx: &mut PlaceCx<'_>) {
        let (scale, axis) = (cx.scale(), self.axis);
        let size = cx.size();
        let (lead_main, lead_cross, inner_main, inner_cross) = if self.padding.is_zero() {
            (
                0_u64,
                0_u64,
                device_px(axis.main(size), scale),
                device_px(axis.cross(size), scale),
            )
        } else {
            let [left, top, right, bottom] = inset_pixels(self.padding, scale);
            let (lm, tm, lc, tc) = match axis {
                Axis::Row => (left, right, top, bottom),
                Axis::Column => (top, bottom, left, right),
            };
            (
                lm,
                lc,
                device_px(axis.main(size), scale).saturating_sub(lm + tm),
                device_px(axis.cross(size), scale).saturating_sub(lc + tc),
            )
        };
        let gap = device_px(self.gap, scale);
        let line_gap = device_px(self.line_gap, scale);

        // Pass 1: count lines and total cross thickness for `align_content`.
        let (mut num_lines, mut total_cross) = (0_u64, 0_u64);
        let mut cursor = cx.first_child();
        while let Some(line) =
            next_line::<LINE>(cx, cursor, axis, self.cross, inner_main, gap, scale)
        {
            if num_lines > 0 {
                total_cross = total_cross.saturating_add(line_gap);
            }
            total_cross = total_cross.saturating_add(line.thickness);
            num_lines += 1;
            cursor = line.next;
        }
        if num_lines == 0 {
            return;
        }

        let free_cross = inner_cross.saturating_sub(total_cross);
        let (cross_lead, mut between_lines, line_weight) =
            distribute(self.align_content, free_cross, num_lines);

        // Pass 2: place every line and every child inside it in whole device pixels.
        let mut at_cross = lead_cross + cross_lead;
        let mut cursor = cx.first_child();
        while let Some(line) =
            next_line::<LINE>(cx, cursor, axis, self.cross, inner_main, gap, scale)
        {
            let free_main = inner_main.saturating_sub(
                line.used_main
                    .saturating_add(gap.saturating_mul(line.count - 1)),
            );
            let (main_lead, mut between, item_weight) =
                distribute(self.main, free_main, line.count);
            let mut at_main = lead_main.saturating_add(main_lead);
            let mut child_opt = Some(line.first);
            for idx in 0..line.count {
                let child = child_opt.expect("counted child in line");
                child_opt = cx.next_sibling(child);
                let child_size = cx.child_size(child);
                let effective = child_cross(self.cross, cx.parent_data(child).align, axis);
                let across = at_cross.saturating_add(match effective {
                    Cross::Baseline if LINE => {
                        let h = device_px(child_size.height, scale);
                        let up = cx.baseline(child).map_or(h, |y| device_px(y, scale).min(h));
                        line.above.saturating_sub(up)
                    }
                    Cross::Start | Cross::Stretch | Cross::Baseline => 0,
                    Cross::End => line
                        .thickness
                        .saturating_sub(device_px(axis.cross(child_size), scale)),
                    Cross::Center => {
                        let room = line
                            .thickness
                            .saturating_sub(device_px(axis.cross(child_size), scale));
                        room - room / 2
                    }
                });
                let offset = axis.size(at_main as f32 / scale, across as f32 / scale);
                cx.place(child, offset.width, offset.height);
                at_main = at_main
                    .saturating_add(device_px(axis.main(child_size), scale))
                    .saturating_add(gap);
                if idx + 1 < line.count {
                    at_main = at_main.saturating_add(between.next(item_weight));
                }
            }
            at_cross = at_cross
                .saturating_add(line.thickness)
                .saturating_add(line_gap);
            if line.next.is_some() {
                at_cross = at_cross.saturating_add(between_lines.next(line_weight));
            }
            cursor = line.next;
        }
    }
}
