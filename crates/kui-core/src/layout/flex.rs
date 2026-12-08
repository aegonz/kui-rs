//! [`Flex`]: children in a row or a column, with Flutter's one-commit
//! semantics.

use kui_types::EdgeInsets;

use super::boxes::{inset_pixels, shrink_constraints};
use super::split::{Shares, device_px};
use super::{AlignSelf, Constraints, Fit, SelfAlign, Size};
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
    pub(super) const fn main(self, size: Size) -> f32 {
        match self {
            Self::Row => size.width,
            Self::Column => size.height,
        }
    }

    /// `size`'s extent across the axis.
    pub(super) const fn cross(self, size: Size) -> f32 {
        match self {
            Self::Row => size.height,
            Self::Column => size.width,
        }
    }

    /// The size `main` along the axis by `cross` across it.
    pub(super) const fn size(self, main: f32, cross: f32) -> Size {
        match self {
            Self::Row => Size::new(main, cross),
            Self::Column => Size::new(cross, main),
        }
    }

    /// The constraints `main` (min, max) along the axis and `cross`
    /// across it.
    pub(super) const fn constraints(self, main: (f32, f32), cross: (f32, f32)) -> Constraints {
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
    /// Across the line (CSS line stretch): stretch children commit last,
    /// tight to the thickest non-stretch child (within the cross max), or
    /// to the cross max when the cross constraint is tight or every child
    /// stretches under a finite cross max (loose when unbounded and every
    /// child stretches).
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

/// Children in a row or a column (Flutter's `Flex`, one commit a child,
/// with per-child [`SelfAlign`], CSS line stretch, and [`EdgeInsets`]
/// padding).
///
/// **Measure.** Incoming constraints are shrunk by `padding` (rounded to
/// whole device pixels). Children without a flex factor
/// ([`super::ParentData`]) that do not need deferred stretching commit
/// first under unbounded main constraints and loose cross ones (tight to
/// the cross max when cross constraints are tight and the child stretches).
/// Main space remaining after non-flex children and gaps is split among
/// flex children by weight, in whole device pixels, largest remainder
/// first, each committed under tight ([`Fit::Tight`]) or loose
/// ([`Fit::Loose`]) share constraints. Under loose cross constraints,
/// stretched children (via [`Cross::Stretch`] or [`AlignSelf::Stretch`])
/// commit last, tight to the thickest non-stretch child (or to the finite
/// cross max when every child stretches).
///
/// **Place.** From its size and the children's committed sizes alone: the
/// inner area less `padding` splits free main space by [`Main`] in whole
/// device pixels, and each child sits across by its effective [`SelfAlign`]
/// (or the container's [`Cross`]). A gap is rounded to whole device pixels.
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
    /// The space inside each edge, in logical units (not negative).
    pub padding: EdgeInsets,
}

impl Flex {
    /// A row: children at the start and the top, no gap, no padding.
    #[must_use]
    pub const fn row() -> Self {
        Self {
            axis: Axis::Row,
            main: Main::Start,
            cross: Cross::Start,
            main_size: MainSize::Max,
            gap: 0.0,
            padding: EdgeInsets::ZERO,
        }
    }

    /// A column: children at the top and the left, no gap, no padding.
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

    /// With `padding` inside each edge.
    #[must_use]
    pub const fn padding(self, padding: EdgeInsets) -> Self {
        Self { padding, ..self }
    }
}

/// Resolve a child's cross alignment against the container's [`Cross`].
#[inline]
pub(super) const fn child_cross(container: Cross, align: SelfAlign, axis: Axis) -> Cross {
    if align.is_auto() {
        return container;
    }
    child_cross_override(container, align, axis)
}

/// Slow path of [`child_cross`] when `align` has a non-`Auto` override on at
/// least one axis.
#[cold]
#[inline]
const fn child_cross_override(container: Cross, align: SelfAlign, axis: Axis) -> Cross {
    let raw = match axis {
        Axis::Row => align.y(),
        Axis::Column => align.x(),
    };
    match raw {
        AlignSelf::Auto => container,
        AlignSelf::Start => Cross::Start,
        AlignSelf::Center => Cross::Center,
        AlignSelf::End => Cross::End,
        AlignSelf::Stretch => Cross::Stretch,
        AlignSelf::Baseline => Cross::Baseline,
    }
}

/// The children's flex factors, in order (0 for a child without one).
fn weights<'c>(cx: &'c MeasureCx<'_>) -> impl Iterator<Item = u64> + 'c {
    std::iter::successors(cx.first_child(), |&at| cx.next_sibling(at))
        .map(|at| u64::from(cx.parent_data(at).flex))
}

/// Build the pixel share splitter for the flex children.
fn flex_shares(cx: &MeasureCx<'_>, free: u64, flexes: u64, weight: u64, equal: bool) -> Shares {
    if equal {
        Shares::equal(free, flexes)
    } else {
        Shares::new(free, weight, || weights(cx))
    }
}

/// Running totals across a `Flex` measure pass.
struct Tally {
    used: u64,
    thickest: f32,
    above: u64,
    below: u64,
}

impl Tally {
    const ZERO: Self = Self {
        used: 0,
        thickest: 0.0,
        above: 0,
        below: 0,
    };

    #[inline]
    fn record<const LINE: bool>(
        &mut self,
        cx: &MeasureCx<'_>,
        axis: Axis,
        scale: f32,
        child: NodeId,
        size: Size,
        cross: Cross,
    ) {
        if LINE && cross == Cross::Baseline {
            let height = device_px(size.height, scale);
            let up = cx
                .baseline(child)
                .map_or(height, |y| device_px(y, scale).min(height));
            self.above = self.above.max(up);
            self.below = self.below.max(height - up);
        }
        self.used += device_px(axis.main(size), scale);
        self.thickest = self.thickest.max(axis.cross(size));
    }

    #[inline]
    fn line_thickness<const LINE: bool>(&self, scale: f32) -> f32 {
        if LINE {
            self.thickest.max((self.above + self.below) as f32 / scale)
        } else {
            self.thickest
        }
    }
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

/// Bitflags recorded in pass 1 of [`Flex::measure_as`].
const SEEN_NON_STRETCH: u8 = 1 << 0;
const SEEN_NON_STRETCH_FLEX: u8 = 1 << 1;
const SEEN_RIGID_STRETCH: u8 = 1 << 2;
const SEEN_STRETCH_FLEX: u8 = 1 << 3;
const SEEN_SHRINK: u8 = 1 << 4;
const SEEN_SHRINK_STRETCH: u8 = 1 << 5;

/// Inline stack capacity for shrinkable children in one [`Flex`] run. Past
/// it, the run spills into one of the window's kept buffers
/// ([`MeasureCx::take_shrink_spill`]), so a wider row allocates only until
/// each kept buffer has grown to the widest row.
const INLINE_SHRINK: usize = 32;

/// Cached natural, floor and target main sizes for one shrinkable child.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ShrinkItem {
    nat: u64,
    min: u64,
    weight: u64,
    target: u64,
    clamped: bool,
    deferred_stretch: bool,
}

/// Proportional deficit solver (`shrink * natural`) with one `BoxProps::min`
/// floor clamp pass and one redistribution pass.
fn solve_shrink_targets(items: &mut [ShrinkItem], deficit: u64, total_weight: u64) {
    let mut shares = Shares::new(deficit, total_weight, || items.iter().map(|it| it.weight));
    let mut clamped_any = false;
    let mut absorbed = 0_u64;
    let mut rem_weight = 0_u64;
    for it in items.iter_mut() {
        let cut = shares.next(it.weight);
        let room = it.nat - it.min;
        if cut > room {
            it.target = it.min;
            it.clamped = true;
            clamped_any = true;
            absorbed = absorbed.saturating_add(room);
        } else {
            it.target = it.nat - cut;
            rem_weight = rem_weight.saturating_add(it.weight);
        }
    }
    if clamped_any && rem_weight > 0 {
        let rem_deficit = deficit.saturating_sub(absorbed);
        let mut rem_shares = Shares::new(rem_deficit, rem_weight, || {
            items
                .iter()
                .map(|it| if it.clamped { 0 } else { it.weight })
        });
        for it in items.iter_mut() {
            if it.clamped {
                continue;
            }
            let cut = rem_shares.next(it.weight);
            it.target = it.nat.saturating_sub(cut).max(it.min);
        }
    }
}

/// Main-axis commit bounds for one shrinkable child.
#[inline]
fn shrink_main_bounds(shrunk: bool, target: u64, fit: Fit, scale: f32) -> (f32, f32) {
    if !shrunk {
        (0.0, f32::INFINITY)
    } else {
        let extent = target as f32 / scale;
        match fit {
            Fit::Tight => (extent, extent),
            Fit::Loose => (0.0, extent),
        }
    }
}

/// Summary of the flex and deferred-stretch children found in pass 1.
struct Pass1 {
    flexes: u64,
    weight: u64,
    equal: bool,
    seen: u8,
}

impl Pass1 {
    #[inline]
    const fn has(&self, flag: u8) -> bool {
        (self.seen & flag) != 0
    }
}

impl Flex {
    /// Whether it lines its children's baselines up: a baseline row.
    fn baselines(&self) -> bool {
        self.cross == Cross::Baseline && self.axis == Axis::Row
    }

    /// Shrink `c` by `self.padding`, returning `(inner, pad_main, pad_cross, pad_top)`.
    #[inline]
    fn padded_constraints(&self, c: Constraints, scale: f32) -> (Constraints, u64, u64, u64) {
        if self.padding.is_zero() {
            return (c, 0, 0, 0);
        }
        let [left, top, right, bottom] = inset_pixels(self.padding, scale);
        let (pad_x, pad_y) = (left + right, top + bottom);
        let inner = shrink_constraints(c, pad_x, pad_y, scale);
        let (pad_main, pad_cross) = match self.axis {
            Axis::Row => (pad_x, pad_y),
            Axis::Column => (pad_y, pad_x),
        };
        (inner, pad_main, pad_cross, top)
    }

    /// Measure, keeping the baseline line only for a baseline row
    /// (`LINE`), so another flex pays nothing for it.
    fn measure_as<const LINE: bool>(&self, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale, axis) = (cx.constraints(), cx.scale(), self.axis);
        let (inner, pad_main, pad_cross, pad_top) = self.padded_constraints(c, scale);
        let main_max = axis.main(inner.max);
        let cross_min = axis.cross(inner.min);
        let cross_max = axis.cross(inner.max);
        let bounded = main_max.is_finite();
        let cross_tight = cross_min == cross_max;
        let gap = device_px(self.gap, scale);

        let mut tally = Tally::ZERO;
        let (mut count, mut flexes, mut weight, mut seen) = (0_u64, 0_u64, 0_u64, 0_u8);
        let mut uniform: Option<u16> = None;

        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            count += 1;
            let data = cx.parent_data(child);
            let effective = if data.align.is_auto() {
                self.cross
            } else {
                child_cross_override(self.cross, data.align, axis)
            };
            if bounded && data.flex > 0 {
                flexes += 1;
                weight += u64::from(data.flex);
                uniform = match uniform {
                    None => Some(data.flex),
                    Some(factor) if factor == data.flex => uniform,
                    Some(_) => Some(0),
                };
                seen |= if effective == Cross::Stretch {
                    SEEN_STRETCH_FLEX
                } else {
                    SEEN_NON_STRETCH_FLEX
                };
                continue;
            }
            if data.shrink != 0 && bounded {
                seen |= SEEN_SHRINK
                    | if effective == Cross::Stretch && !cross_tight {
                        SEEN_SHRINK_STRETCH
                    } else if effective == Cross::Stretch {
                        0
                    } else {
                        SEEN_NON_STRETCH
                    };
                continue;
            }
            let cross = if effective == Cross::Stretch {
                if !cross_tight {
                    seen |= SEEN_RIGID_STRETCH;
                    continue;
                }
                (cross_max, cross_max)
            } else {
                seen |= SEEN_NON_STRETCH;
                (0.0, cross_max)
            };
            let size = cx.measure(child, axis.constraints((0.0, f32::INFINITY), cross));
            tally.record::<LINE>(cx, axis, scale, child, size, effective);
        }
        let p1 = Pass1 {
            flexes,
            weight,
            equal: uniform != Some(0),
            seen,
        };
        let gaps = gap * count.saturating_sub(1);
        let has_deferred =
            !cross_tight && p1.has(SEEN_RIGID_STRETCH | SEEN_STRETCH_FLEX | SEEN_SHRINK_STRETCH);
        if p1.has(SEEN_SHRINK) {
            self.measure_with_shrink::<LINE>(
                cx,
                &p1,
                &mut tally,
                main_max,
                (cross_min, cross_max),
                cross_tight,
                gaps,
                scale,
            );
        } else if !has_deferred {
            if p1.weight > 0 {
                self.commit_flex_direct::<LINE>(
                    cx,
                    &p1,
                    &mut tally,
                    main_max,
                    cross_max,
                    cross_tight,
                    gaps,
                    scale,
                );
            }
        } else {
            self.commit_deferred_stretch::<LINE>(
                cx,
                &p1,
                &mut tally,
                main_max,
                (cross_min, cross_max),
                gaps,
                scale,
            );
        }

        let length = match self.main_size {
            MainSize::Max if bounded => main_max,
            _ => (tally.used + gaps) as f32 / scale,
        };
        self.finish_size::<LINE>(
            cx, c, &p1, &tally, length, cross_max, pad_main, pad_cross, pad_top, scale,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn finish_size<const LINE: bool>(
        &self,
        cx: &mut MeasureCx<'_>,
        c: Constraints,
        p1: &Pass1,
        tally: &Tally,
        length: f32,
        cross_max: f32,
        pad_main: u64,
        pad_cross: u64,
        pad_top: u64,
        scale: f32,
    ) -> Size {
        let all_stretch = !p1.has(SEEN_NON_STRETCH | SEEN_NON_STRETCH_FLEX)
            && (p1.has(SEEN_RIGID_STRETCH | SEEN_STRETCH_FLEX | SEEN_SHRINK_STRETCH)
                || self.cross == Cross::Stretch);
        let thickness = if all_stretch && cross_max.is_finite() {
            cross_max
        } else if LINE {
            cx.set_baseline((pad_top + tally.above) as f32 / scale);
            tally.line_thickness::<true>(scale)
        } else {
            tally.thickest
        };
        if pad_main == 0 && pad_cross == 0 {
            c.constrain(self.axis.size(length, thickness))
        } else {
            let outer_main = (device_px(length, scale) + pad_main) as f32 / scale;
            let outer_cross = (device_px(thickness, scale) + pad_cross) as f32 / scale;
            c.constrain(self.axis.size(outer_main, outer_cross))
        }
    }

    /// Out-of-line opt-in `shrink` path:
    /// dry-queries each shrinkable child's natural size once, computes
    /// proportional `shrink * natural` deficit cuts with one `BoxProps::min`
    /// floor clamp pass, and commits every remaining child strictly once
    /// (preserving flex shares and deferred CSS line stretching). Kept cold
    /// and out of line so rows with no `shrink > 0` child pay nothing.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn measure_with_shrink<const LINE: bool>(
        &self,
        cx: &mut MeasureCx<'_>,
        p1: &Pass1,
        tally: &mut Tally,
        main_max: f32,
        (cross_min, cross_max): (f32, f32),
        cross_tight: bool,
        gaps: u64,
        scale: f32,
    ) {
        let axis = self.axis;
        let mut inline = [ShrinkItem::default(); INLINE_SHRINK];
        let mut spill: Option<Vec<ShrinkItem>> = None;
        let (n_shrink, total_nat, total_weight, rigid_stretch_used) =
            self.collect_shrink_items(cx, cross_max, cross_tight, scale, &mut inline, &mut spill);
        let items: &mut [ShrinkItem] = match spill.as_mut() {
            Some(heap) => heap,
            None => &mut inline[..n_shrink],
        };

        // 2. Proportional deficit distribution (`shrink * natural`) with one
        //    `BoxProps::min` floor clamp + single redistribution pass.
        let avail = device_px(main_max, scale);
        let needed = tally
            .used
            .saturating_add(rigid_stretch_used)
            .saturating_add(total_nat)
            .saturating_add(gaps);
        let deficit = needed.saturating_sub(avail);
        let shrunk = deficit > 0 && total_weight > 0;
        if shrunk {
            solve_shrink_targets(items, deficit, total_weight);
        }

        // 3. Commit all non-deferred-stretch shrinkable children now (so their
        //    sizes feed `tally.used`, `tally.thickest`, and baselines).
        let mut shrink_deferred_main = 0_u64;
        let mut idx = 0_usize;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            if data.flex > 0 || data.shrink == 0 {
                continue;
            }
            let item = items[idx];
            idx += 1;
            if item.deferred_stretch {
                shrink_deferred_main = shrink_deferred_main.saturating_add(item.target);
                continue;
            }
            let effective = child_cross(self.cross, data.align, axis);
            let cross = if cross_tight && effective == Cross::Stretch {
                (cross_max, cross_max)
            } else {
                (0.0, cross_max)
            };
            let main = shrink_main_bounds(shrunk, item.target, data.fit, scale);
            let size = cx.measure(child, axis.constraints(main, cross));
            tally.record::<LINE>(cx, axis, scale, child, size, effective);
        }

        // 4. Commit remaining flex and deferred-stretch children.
        let has_deferred =
            !cross_tight && p1.has(SEEN_RIGID_STRETCH | SEEN_STRETCH_FLEX | SEEN_SHRINK_STRETCH);
        if has_deferred {
            self.commit_shrink_deferred::<LINE>(
                cx,
                p1,
                tally,
                items,
                shrunk,
                avail,
                rigid_stretch_used,
                shrink_deferred_main,
                (cross_min, cross_max),
                gaps,
                scale,
            );
        } else if p1.weight > 0 {
            self.commit_flex_direct::<LINE>(
                cx,
                p1,
                tally,
                main_max,
                cross_max,
                cross_tight,
                gaps,
                scale,
            );
        }
        if let Some(heap) = spill {
            cx.keep_shrink_spill(heap);
        }
    }

    /// Dry-query shrinkable children (and any rigid deferred-stretch children)
    /// once to collect their natural sizes, `BoxProps::min` floors, and weights.
    fn collect_shrink_items(
        &self,
        cx: &mut MeasureCx<'_>,
        cross_max: f32,
        cross_tight: bool,
        scale: f32,
        inline: &mut [ShrinkItem; INLINE_SHRINK],
        spill: &mut Option<Vec<ShrinkItem>>,
    ) -> (usize, u64, u64, u64) {
        let axis = self.axis;
        let (mut n_shrink, mut total_nat, mut total_weight, mut rigid_stretch_used) =
            (0_usize, 0_u64, 0_u64, 0_u64);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            if data.flex > 0 {
                continue;
            }
            let effective = child_cross(self.cross, data.align, axis);
            if data.shrink == 0 {
                if !cross_tight && effective == Cross::Stretch {
                    let dry = cx.size_of(
                        child,
                        axis.constraints((0.0, f32::INFINITY), (0.0, cross_max)),
                    );
                    rigid_stretch_used += device_px(axis.main(dry), scale);
                }
                continue;
            }
            let cross = if cross_tight && effective == Cross::Stretch {
                (cross_max, cross_max)
            } else {
                (0.0, cross_max)
            };
            let dry = cx.size_of(child, axis.constraints((0.0, f32::INFINITY), cross));
            let nat = device_px(axis.main(dry), scale);
            let min = device_px(axis.main(cx.box_props(child).min), scale).min(nat);
            let weight = u64::from(data.shrink).saturating_mul(nat);
            let item = ShrinkItem {
                nat,
                min,
                weight,
                target: nat,
                clamped: false,
                deferred_stretch: !cross_tight && effective == Cross::Stretch,
            };
            total_nat = total_nat.saturating_add(nat);
            total_weight = total_weight.saturating_add(weight);
            match spill {
                None if n_shrink < INLINE_SHRINK => inline[n_shrink] = item,
                _ => spill
                    .get_or_insert_with(|| {
                        let mut heap = cx.take_shrink_spill();
                        heap.reserve(INLINE_SHRINK * 2);
                        heap.extend_from_slice(&inline[..n_shrink]);
                        heap
                    })
                    .push(item),
            }
            n_shrink += 1;
        }
        (n_shrink, total_nat, total_weight, rigid_stretch_used)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_shrink_deferred<const LINE: bool>(
        &self,
        cx: &mut MeasureCx<'_>,
        p1: &Pass1,
        tally: &mut Tally,
        items: &[ShrinkItem],
        shrunk: bool,
        avail: u64,
        rigid_stretch_used: u64,
        shrink_deferred_main: u64,
        (cross_min, cross_max): (f32, f32),
        gaps: u64,
        scale: f32,
    ) {
        let axis = self.axis;
        let free = avail.saturating_sub(
            tally
                .used
                .saturating_add(rigid_stretch_used)
                .saturating_add(shrink_deferred_main)
                .saturating_add(gaps),
        );
        if p1.has(SEEN_NON_STRETCH_FLEX) {
            let mut shares = flex_shares(cx, free, p1.flexes, p1.weight, p1.equal);
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                let data = cx.parent_data(child);
                if data.flex == 0 {
                    continue;
                }
                let slot = if p1.equal { 1 } else { u64::from(data.flex) };
                let extent = shares.next(slot) as f32 / scale;
                let effective = child_cross(self.cross, data.align, axis);
                if effective == Cross::Stretch {
                    continue;
                }
                let main = match data.fit {
                    Fit::Tight => (extent, extent),
                    Fit::Loose => (0.0, extent),
                };
                let size = cx.measure(child, axis.constraints(main, (0.0, cross_max)));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            }
        }

        let any_non_stretch = p1.has(SEEN_NON_STRETCH | SEEN_NON_STRETCH_FLEX);
        let stretch_cross = if any_non_stretch {
            let line = tally
                .line_thickness::<LINE>(scale)
                .max(cross_min)
                .min(cross_max);
            (line, line)
        } else if cross_max.is_finite() {
            (cross_max, cross_max)
        } else {
            (0.0, f32::INFINITY)
        };

        let mut idx = 0_usize;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            if data.flex > 0 {
                continue;
            }
            let effective = child_cross(self.cross, data.align, axis);
            if data.shrink > 0 {
                let item = items[idx];
                idx += 1;
                if !item.deferred_stretch {
                    continue;
                }
                let main = shrink_main_bounds(shrunk, item.target, data.fit, scale);
                let size = cx.measure(child, axis.constraints(main, stretch_cross));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            } else if effective == Cross::Stretch {
                let size = cx.measure(child, axis.constraints((0.0, f32::INFINITY), stretch_cross));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            }
        }

        if p1.has(SEEN_STRETCH_FLEX) {
            let flex_free = if p1.has(SEEN_NON_STRETCH_FLEX) {
                free
            } else {
                avail.saturating_sub(tally.used.saturating_add(gaps))
            };
            let mut shares = flex_shares(cx, flex_free, p1.flexes, p1.weight, p1.equal);
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                let data = cx.parent_data(child);
                if data.flex == 0 {
                    continue;
                }
                let slot = if p1.equal { 1 } else { u64::from(data.flex) };
                let extent = shares.next(slot) as f32 / scale;
                let effective = child_cross(self.cross, data.align, axis);
                if effective != Cross::Stretch {
                    continue;
                }
                let main = match data.fit {
                    Fit::Tight => (extent, extent),
                    Fit::Loose => (0.0, extent),
                };
                let size = cx.measure(child, axis.constraints(main, stretch_cross));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            }
        }
    }

    /// Fast-path pass 2: commit all flex children when no child needs
    /// deferred CSS line stretching (tight cross, or no stretched children).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn commit_flex_direct<const LINE: bool>(
        &self,
        cx: &mut MeasureCx<'_>,
        p1: &Pass1,
        tally: &mut Tally,
        main_max: f32,
        cross_max: f32,
        cross_tight: bool,
        gaps: u64,
        scale: f32,
    ) {
        let axis = self.axis;
        let free = device_px(main_max, scale).saturating_sub(tally.used + gaps);
        let mut shares = flex_shares(cx, free, p1.flexes, p1.weight, p1.equal);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            if data.flex == 0 {
                continue;
            }
            let effective = child_cross(self.cross, data.align, axis);
            let cross = if cross_tight && effective == Cross::Stretch {
                (cross_max, cross_max)
            } else {
                (0.0, cross_max)
            };
            let slot = if p1.equal { 1 } else { u64::from(data.flex) };
            let extent = shares.next(slot) as f32 / scale;
            let main = match data.fit {
                Fit::Tight => (extent, extent),
                Fit::Loose => (0.0, extent),
            };
            let size = cx.measure(child, axis.constraints(main, cross));
            tally.record::<LINE>(cx, axis, scale, child, size, effective);
        }
    }

    /// CSS line-stretch pass under loose cross constraints: commit non-stretch
    /// flex children first (reserving rigid-stretch main widths if both
    /// coexist), then commit all stretched children tight to the line.
    /// Kept out of line so the common non-deferred measure loop stays compact
    /// and inlines `MeasureCx::measure`.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_deferred_stretch<const LINE: bool>(
        &self,
        cx: &mut MeasureCx<'_>,
        p1: &Pass1,
        tally: &mut Tally,
        main_max: f32,
        (cross_min, cross_max): (f32, f32),
        gaps: u64,
        scale: f32,
    ) {
        let axis = self.axis;
        let bounded = main_max.is_finite();
        let any_non_stretch = p1.has(SEEN_NON_STRETCH | SEEN_NON_STRETCH_FLEX);

        if !p1.has(SEEN_NON_STRETCH_FLEX) {
            // Every non-stretch child is already committed, so the line cross
            // size is known now: commit rigid stretch children first so their
            // exact committed main width feeds `free` for flex stretch children.
            let stretch_cross = if any_non_stretch {
                let line = tally
                    .line_thickness::<LINE>(scale)
                    .max(cross_min)
                    .min(cross_max);
                (line, line)
            } else if cross_max.is_finite() {
                (cross_max, cross_max)
            } else {
                (0.0, f32::INFINITY)
            };
            if p1.has(SEEN_RIGID_STRETCH) {
                let mut next = cx.first_child();
                while let Some(child) = next {
                    next = cx.next_sibling(child);
                    let data = cx.parent_data(child);
                    if bounded && data.flex > 0 {
                        continue;
                    }
                    let effective = child_cross(self.cross, data.align, axis);
                    if effective != Cross::Stretch {
                        continue;
                    }
                    let size =
                        cx.measure(child, axis.constraints((0.0, f32::INFINITY), stretch_cross));
                    tally.record::<LINE>(cx, axis, scale, child, size, effective);
                }
            }
            if p1.weight > 0 {
                let free = device_px(main_max, scale).saturating_sub(tally.used + gaps);
                let mut shares = flex_shares(cx, free, p1.flexes, p1.weight, p1.equal);
                let mut next = cx.first_child();
                while let Some(child) = next {
                    next = cx.next_sibling(child);
                    let data = cx.parent_data(child);
                    if data.flex == 0 {
                        continue;
                    }
                    let slot = if p1.equal { 1 } else { u64::from(data.flex) };
                    let extent = shares.next(slot) as f32 / scale;
                    let main = match data.fit {
                        Fit::Tight => (extent, extent),
                        Fit::Loose => (0.0, extent),
                    };
                    let size = cx.measure(child, axis.constraints(main, stretch_cross));
                    tally.record::<LINE>(cx, axis, scale, child, size, Cross::Stretch);
                }
            }
            return;
        }

        self.commit_mixed_stretch::<LINE>(
            cx,
            p1,
            tally,
            main_max,
            (cross_min, cross_max),
            gaps,
            scale,
        );
    }

    /// Mixed non-stretch flex children + deferred stretch children under loose
    /// cross constraints: reserve rigid-stretch main widths, commit
    /// non-stretch flex children to finalize the line, then commit all stretch
    /// children tight to it.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_mixed_stretch<const LINE: bool>(
        &self,
        cx: &mut MeasureCx<'_>,
        p1: &Pass1,
        tally: &mut Tally,
        main_max: f32,
        (cross_min, cross_max): (f32, f32),
        gaps: u64,
        scale: f32,
    ) {
        let axis = self.axis;
        let mut reserved_main = 0_u64;
        if p1.has(SEEN_RIGID_STRETCH) {
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                let data = cx.parent_data(child);
                if data.flex == 0 && child_cross(self.cross, data.align, axis) == Cross::Stretch {
                    let dry = cx.size_of(
                        child,
                        axis.constraints((0.0, f32::INFINITY), (0.0, cross_max)),
                    );
                    reserved_main += device_px(axis.main(dry), scale);
                }
            }
        }
        let free = device_px(main_max, scale).saturating_sub(tally.used + reserved_main + gaps);
        {
            let mut shares = flex_shares(cx, free, p1.flexes, p1.weight, p1.equal);
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                let data = cx.parent_data(child);
                if data.flex == 0 {
                    continue;
                }
                let slot = if p1.equal { 1 } else { u64::from(data.flex) };
                let extent = shares.next(slot) as f32 / scale;
                let effective = child_cross(self.cross, data.align, axis);
                if effective == Cross::Stretch {
                    continue;
                }
                let main = match data.fit {
                    Fit::Tight => (extent, extent),
                    Fit::Loose => (0.0, extent),
                };
                let size = cx.measure(child, axis.constraints(main, (0.0, cross_max)));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            }
        }
        let line = tally
            .line_thickness::<LINE>(scale)
            .max(cross_min)
            .min(cross_max);
        let stretch_cross = (line, line);
        let mut shares = if p1.has(SEEN_STRETCH_FLEX) {
            Some(flex_shares(cx, free, p1.flexes, p1.weight, p1.equal))
        } else {
            None
        };
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            let effective = child_cross(self.cross, data.align, axis);
            if data.flex > 0 {
                let Some(shares) = shares.as_mut() else {
                    continue;
                };
                let slot = if p1.equal { 1 } else { u64::from(data.flex) };
                let extent = shares.next(slot) as f32 / scale;
                if effective != Cross::Stretch {
                    continue;
                }
                let main = match data.fit {
                    Fit::Tight => (extent, extent),
                    Fit::Loose => (0.0, extent),
                };
                let size = cx.measure(child, axis.constraints(main, stretch_cross));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            } else if effective == Cross::Stretch {
                let size = cx.measure(child, axis.constraints((0.0, f32::INFINITY), stretch_cross));
                tally.record::<LINE>(cx, axis, scale, child, size, effective);
            }
        }
    }

    /// Place, as [`Self::measure_as`].
    fn place_as<const LINE: bool>(&self, cx: &mut PlaceCx<'_>) {
        let (scale, axis) = (cx.scale(), self.axis);
        let size = cx.size();
        let (lead_main, lead_cross, inner_main, thickness) = if self.padding.is_zero() {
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
            if LINE && child_cross(self.cross, cx.parent_data(child).align, axis) == Cross::Baseline
            {
                line = line.max(up(cx, child));
            }
        }
        if count == 0 {
            return;
        }
        let free = inner_main.saturating_sub(used + gap * (count - 1));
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
        let mut at = lead_main + lead;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let child_size = cx.child_size(child);
            let align = cx.parent_data(child).align;
            let effective = if align.is_auto() {
                self.cross
            } else {
                child_cross_override(self.cross, align, axis)
            };
            let across = lead_cross
                + match effective {
                    Cross::Baseline if LINE => line.saturating_sub(up(cx, child)),
                    Cross::Start | Cross::Stretch | Cross::Baseline => 0,
                    Cross::End => {
                        thickness.saturating_sub(device_px(axis.cross(child_size), scale))
                    }
                    Cross::Center => {
                        let room =
                            thickness.saturating_sub(device_px(axis.cross(child_size), scale));
                        room - room / 2
                    }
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
