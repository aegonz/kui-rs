//! [`Flex`]: children in a row or a column, with Flutter's one-commit
//! semantics.

use super::split::{Shares, device_px};
use super::{Constraints, Fit, Size};
use crate::node::NodeId;
use crate::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// The axis a [`Flex`] lays its children along: its main axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Axis {
    /// Left to right.
    #[default]
    Row,
    /// Top to bottom.
    Column,
}

impl Axis {
    /// `size`'s extent along the axis.
    const fn main(self, size: Size) -> f32 {
        match self {
            Self::Row => size.width,
            Self::Column => size.height,
        }
    }

    /// `size`'s extent across the axis.
    const fn cross(self, size: Size) -> f32 {
        match self {
            Self::Row => size.height,
            Self::Column => size.width,
        }
    }

    /// The size `main` along the axis by `cross` across it.
    const fn size(self, main: f32, cross: f32) -> Size {
        match self {
            Self::Row => Size::new(main, cross),
            Self::Column => Size::new(cross, main),
        }
    }

    /// The constraints `main` (min, max) along the axis and `cross`
    /// across it.
    const fn constraints(self, main: (f32, f32), cross: (f32, f32)) -> Constraints {
        Constraints {
            min: self.size(main.0, cross.0),
            max: self.size(main.1, cross.1),
        }
    }
}

/// Where a [`Flex`] puts its children along its main axis, in the space
/// they leave free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Main {
    /// Packed at the start.
    #[default]
    Start,
    /// Packed at the end.
    End,
    /// Packed in the middle (the odd pixel before).
    Center,
    /// The free space between the children; none at the ends (one child
    /// sits at the start).
    SpaceBetween,
    /// The free space around each child: half as much at the ends as
    /// between two.
    SpaceAround,
    /// The free space in equal parts before, between and after.
    SpaceEvenly,
}

/// Where a [`Flex`] puts each child across its main axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Cross {
    /// At the start.
    #[default]
    Start,
    /// At the end.
    End,
    /// In the middle (the odd pixel before).
    Center,
    /// Across the whole of it: each child is committed tight to the cross
    /// constraints' max (loose when that is unbounded).
    Stretch,
    /// A row's children with their baselines on one line (a child that
    /// declares none has its bottom there): the row is as thick as the
    /// most above the line and the most below it, and declares the line
    /// as its own baseline. A column's are at the start.
    Baseline,
}

/// How long a [`Flex`] is along its main axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MainSize {
    /// As long as its constraints allow (as long as its children when
    /// they are unbounded).
    #[default]
    Max,
    /// As long as its children and gaps.
    Min,
}

/// Children in a row or a column (Flutter's `Flex`, one commit a child).
///
/// **Measure.** The children without a flex factor ([`super::ParentData`])
/// are committed first, under unbounded main constraints and loose cross
/// ones (tight to the cross max under [`Cross::Stretch`]). The main space
/// they and the gaps leave is split among the flex children by weight, in
/// whole device pixels, largest remainder first, and each is
/// committed once under main constraints tight to its share ([`Fit::Tight`])
/// or up to it ([`Fit::Loose`]). Under unbounded main constraints there is
/// no space to split, so a flex child is committed as one without. The
/// flex is [`MainSize`] long and as thick as its thickest child (the cross
/// max under a bounded stretch; the most above and below the line for a
/// baseline row), within its constraints.
///
/// **Place.** From its size and the children's committed sizes alone: the
/// free space along the main axis (none when the children overflow) is
/// split by [`Main`] in whole device pixels, and each child is put across
/// by [`Cross`]. A gap is rounded to whole device pixels.
///
/// Cost: a run commits each child once and walks the children twice.
/// When the flex factors differ and a pixel is left over, it walks them
/// `ceil(log2(W)) + 1` more times to split the space (`W` the factors'
/// sum); equal factors need no more. A place walks the children twice.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Flex {
    /// The main axis.
    pub axis: Axis,
    /// Along it.
    pub main: Main,
    /// Across it.
    pub cross: Cross,
    /// Its length along it.
    pub main_size: MainSize,
    /// The space between two children, in logical units (not negative).
    pub gap: f32,
}

impl Flex {
    /// A row: children at the start and the top, no gap.
    #[must_use]
    pub const fn row() -> Self {
        Self {
            axis: Axis::Row,
            main: Main::Start,
            cross: Cross::Start,
            main_size: MainSize::Max,
            gap: 0.0,
        }
    }

    /// A column: children at the top and the left, no gap.
    #[must_use]
    pub const fn column() -> Self {
        Self {
            axis: Axis::Column,
            ..Self::row()
        }
    }

    /// With `main` along the axis.
    #[must_use]
    pub const fn main(self, main: Main) -> Self {
        Self { main, ..self }
    }

    /// With `cross` across it.
    #[must_use]
    pub const fn cross(self, cross: Cross) -> Self {
        Self { cross, ..self }
    }

    /// `main_size` long.
    #[must_use]
    pub const fn main_size(self, main_size: MainSize) -> Self {
        Self { main_size, ..self }
    }

    /// With `gap` between two children.
    #[must_use]
    pub const fn gap(self, gap: f32) -> Self {
        Self { gap, ..self }
    }
}

/// The children's flex factors, in order (0 for a child without one).
fn weights<'c>(cx: &'c MeasureCx<'_>) -> impl Iterator<Item = u64> + 'c {
    std::iter::successors(cx.first_child(), |&at| cx.next_sibling(at))
        .map(|at| u64::from(cx.parent_data(at).flex))
}

/// The children, in order.
fn children<'c>(cx: &'c PlaceCx<'_>) -> impl Iterator<Item = NodeId> + 'c {
    std::iter::successors(cx.first_child(), |&at| cx.next_sibling(at))
}

impl Body for Flex {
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

impl Flex {
    /// Whether it lines its children's baselines up: a baseline row.
    fn baselines(&self) -> bool {
        self.cross == Cross::Baseline && self.axis == Axis::Row
    }

    /// Measure, keeping the baseline line only for a baseline row
    /// (`LINE`), so another flex pays nothing for it.
    fn measure_as<const LINE: bool>(&self, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale, axis) = (cx.constraints(), cx.scale(), self.axis);
        let main_max = axis.main(c.max);
        let cross_max = axis.cross(c.max);
        let bounded = main_max.is_finite();
        let stretch = self.cross == Cross::Stretch && cross_max.is_finite();
        let cross = if stretch {
            (cross_max, cross_max)
        } else {
            (0.0, cross_max)
        };
        let gap = device_px(self.gap, scale);
        // The most a child has above its baseline and below it (pixels).
        let (mut above, mut below) = (0_u64, 0_u64);
        let mut line = |cx: &MeasureCx<'_>, child: NodeId, size: Size| {
            if LINE {
                let height = device_px(size.height, scale);
                let up = cx
                    .baseline(child)
                    .map_or(height, |y| device_px(y, scale).min(height));
                above = above.max(up);
                below = below.max(height - up);
            }
        };
        // Pixels the committed children take, and the thickest; the flex
        // children, their factors' sum, and the factor they all have (0
        // when they differ).
        let (mut count, mut used, mut thickest) = (0_u64, 0_u64, 0.0_f32);
        let (mut flexes, mut weight, mut uniform) = (0_u64, 0_u64, None);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            count += 1;
            let flex = cx.parent_data(child).flex;
            if bounded && flex > 0 {
                flexes += 1;
                weight += u64::from(flex);
                uniform = match uniform {
                    None => Some(flex),
                    Some(factor) if factor == flex => uniform,
                    Some(_) => Some(0),
                };
                continue;
            }
            let size = cx.measure(child, axis.constraints((0.0, f32::INFINITY), cross));
            line(cx, child, size);
            used += device_px(axis.main(size), scale);
            thickest = thickest.max(axis.cross(size));
        }
        let gaps = gap * count.saturating_sub(1);
        if weight > 0 {
            let free = device_px(main_max, scale).saturating_sub(used + gaps);
            // Equal factors split equally, a slot a child.
            let equal = uniform != Some(0);
            let mut shares = if equal {
                Shares::equal(free, flexes)
            } else {
                let view: &MeasureCx<'_> = cx;
                Shares::new(free, weight, || weights(view))
            };
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                let data = cx.parent_data(child);
                if data.flex == 0 {
                    continue;
                }
                let slot = if equal { 1 } else { u64::from(data.flex) };
                let extent = shares.next(slot) as f32 / scale;
                let main = match data.fit {
                    Fit::Tight => (extent, extent),
                    Fit::Loose => (0.0, extent),
                };
                let size = cx.measure(child, axis.constraints(main, cross));
                line(cx, child, size);
                used += device_px(axis.main(size), scale);
                thickest = thickest.max(axis.cross(size));
            }
        }
        let length = match self.main_size {
            MainSize::Max if bounded => main_max,
            _ => (used + gaps) as f32 / scale,
        };
        let thickness = if stretch {
            cross_max
        } else if LINE {
            cx.set_baseline(above as f32 / scale);
            (above + below) as f32 / scale
        } else {
            thickest
        };
        c.constrain(axis.size(length, thickness))
    }

    /// Place, as [`Self::measure_as`].
    fn place_as<const LINE: bool>(&self, cx: &mut PlaceCx<'_>) {
        let (scale, axis) = (cx.scale(), self.axis);
        let size = cx.size();
        let thickness = device_px(axis.cross(size), scale);
        let gap = device_px(self.gap, scale);
        // A child's pixels above its baseline (its height without one).
        let up = |cx: &PlaceCx<'_>, child: NodeId| {
            let height = device_px(cx.child_size(child).height, scale);
            cx.baseline(child)
                .map_or(height, |y| device_px(y, scale).min(height))
        };
        let (mut count, mut used, mut line) = (0_u64, 0_u64, 0_u64);
        for child in children(cx) {
            count += 1;
            used += device_px(axis.main(cx.child_size(child)), scale);
            if LINE {
                line = line.max(up(cx, child));
            }
        }
        if count == 0 {
            return;
        }
        let free = device_px(axis.main(size), scale).saturating_sub(used + gap * (count - 1));
        // The space before the first child, and the shares between two
        // (each of `weight`).
        let (lead, mut between, weight) = match self.main {
            Main::Start => (0, Shares::NONE, 0),
            Main::End => (free, Shares::NONE, 0),
            Main::Center => (free - free / 2, Shares::NONE, 0),
            Main::SpaceBetween => (0, Shares::equal(free, count - 1), 1),
            Main::SpaceEvenly => {
                let mut shares = Shares::equal(free, count + 1);
                (shares.next(1), shares, 1)
            }
            Main::SpaceAround => {
                // A half share at each end, a whole one between two.
                let ends = |slot: u64| if slot == 0 || slot == count { 1 } else { 2 };
                let mut shares = Shares::new(free, 2 * count, || (0..=count).map(ends));
                (shares.next(1), shares, 2)
            }
        };
        let mut at = lead;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let child_size = cx.child_size(child);
            let room = thickness.saturating_sub(device_px(axis.cross(child_size), scale));
            let across = match self.cross {
                Cross::Baseline if LINE => line - up(cx, child),
                Cross::Start | Cross::Stretch | Cross::Baseline => 0,
                Cross::End => room,
                Cross::Center => room - room / 2,
            };
            let offset = axis.size(at as f32 / scale, across as f32 / scale);
            cx.place(child, offset.width, offset.height);
            at += device_px(axis.main(child_size), scale) + gap;
            if next.is_some() {
                at += between.next(weight);
            }
        }
    }
}
