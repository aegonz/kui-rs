//! Single-line text that ellipsizes to its available width and shows a
//! cursor-following tooltip with the full text — but *only* when the text is
//! actually clipped.
//!
//! This composes the existing [`TextView`](crate::component::primitives::TextView)
//! (`.truncate()` for the visible single-line + ellipsis label) with the
//! existing [`Tooltip`](crate::overlay::Tooltip) machinery (hover tracking,
//! follow-cursor, hover delay, overlay emission). The only new behavior is a
//! truncation *gate*: at layout the element measures the full string's
//! intrinsic single-line width against the available width and arms the
//! tooltip only when the text overflows. When the text fits, the tooltip is
//! disarmed — it emits no overlay and arms no hover-delay timer, so a label
//! that fits does zero tooltip work.
//!
//! The headline use is a data-table subtitle cell that ellipsizes long
//! company names: hovering a clipped name reveals the full name at the cursor;
//! hovering a name that fits does nothing.

use std::sync::Arc;
use std::time::Duration;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, Lifecycle, View};
use crate::component::{AnyView, ElementNode};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::overlay::{Tooltip, TooltipElement};
use crate::render::RenderContext;
use crate::scheduler::SchedulerBinding;
use crate::style::Color;

use super::text::TextView;

/// Slack added to the available width before declaring the text truncated, so
/// a string that measures *exactly* the available width (sub-pixel rounding in
/// the shaper) is treated as fitting rather than spuriously armed.
const TRUNCATION_EPSILON: f32 = 0.5;

/// Create a single-line text view that ellipsizes to the available width and,
/// **only when it is actually clipped**, shows a cursor-following tooltip with
/// the full text.
///
/// The tooltip is gated on real truncation: a name that fits its cell shows no
/// tooltip and emits no overlay; a name that overflows shows a follow-cursor
/// tooltip of the full string. Configure via the [`TruncatingText`] builder
/// (`.font_size`, `.color`, `.font_family`, `.tooltip_delay`).
///
/// # Example
///
/// ```ignore
/// use std::time::Duration;
/// use kui::truncating_text_with_tooltip;
/// use kui::LayoutModifiers;
///
/// truncating_text_with_tooltip(company.name.clone())
///     .font_size(13.0)
///     .tooltip_delay(Duration::from_millis(300))
///     .frame_width(120.0)
/// ```
pub fn truncating_text_with_tooltip(full: impl Into<String>) -> TruncatingText {
    TruncatingText::new(full)
}

/// Builder + view for [`truncating_text_with_tooltip`].
///
/// Mirrors the subset of [`TextView`] setters a table subtitle needs
/// (`font_size`, `color`, `font_family`) plus `tooltip_delay` for the hover
/// dwell time. The display text always truncates to a single line with an
/// ellipsis; the tooltip carries the full, untruncated string.
#[derive(Debug, Clone)]
pub struct TruncatingText {
    full: String,
    font_size: Option<f32>,
    color: Option<Color>,
    font_family: Option<String>,
    tooltip_delay: Option<Duration>,
}

impl TruncatingText {
    fn new(full: impl Into<String>) -> Self {
        Self {
            full: full.into(),
            font_size: None,
            color: None,
            font_family: None,
            tooltip_delay: None,
        }
    }

    /// Set the font size of both the displayed label and the tooltip text.
    #[inline]
    #[must_use]
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    /// Set the text color of the displayed label.
    #[inline]
    #[must_use]
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Set the font family by name (matches [`TextView::font_family`]).
    #[inline]
    #[must_use]
    pub fn font_family(mut self, family: impl Into<String>) -> Self {
        self.font_family = Some(family.into());
        self
    }

    /// Set the hover dwell before the tooltip appears. Defaults to the
    /// standard tooltip delay when unset.
    #[inline]
    #[must_use]
    pub fn tooltip_delay(mut self, delay: Duration) -> Self {
        self.tooltip_delay = Some(delay);
        self
    }

    /// Build the displayed single-line ellipsizing label.
    fn display_text(&self) -> TextView {
        let mut text = TextView::new(self.full.clone()).truncate();
        if let Some(size) = self.font_size {
            text = text.font_size(size);
        }
        if let Some(color) = self.color {
            text = text.color(color);
        }
        if let Some(family) = &self.font_family {
            text = text.font_family(family.clone());
        }
        text
    }

    /// Build the gated, follow-cursor tooltip wrapping the display label.
    fn tooltip_view(&self) -> Tooltip<TextView> {
        let mut tooltip = Tooltip::new(self.display_text(), self.full.clone()).follow_cursor();
        if let Some(delay) = self.tooltip_delay {
            tooltip = tooltip.delay(delay);
        }
        tooltip
    }
}

impl View for TruncatingText {
    type Element = TruncatingTextElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        TruncatingTextElement {
            id: ElementId::new(),
            child: self.tooltip_view().build_any(ctx),
            child_bounds: Rect::ZERO,
            full: self.full.clone(),
            font_size: self.font_size,
            font_family: self.font_family.clone(),
            truncated: false,
            scheduler: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let metadata_changed = element.full != self.full
            || element.font_size != self.font_size
            || element.font_family != self.font_family;
        element.full = self.full.clone();
        element.font_size = self.font_size;
        element.font_family = self.font_family.clone();

        // Reconcile the wrapped Tooltip<TextView>. A truncation gate set on the
        // old child must survive the reconcile, so re-apply it after.
        let armed_before = element
            .child_tooltip_mut()
            .map(|t| t.is_armed())
            .unwrap_or(true);
        let tooltip = self.tooltip_view();
        let child_changed = tooltip.rebuild(element.child_tooltip_expect(), ctx);
        if let Some(child) = element.child_tooltip_mut() {
            child.set_armed(armed_before);
        }

        element.dirty.clear_rebuild();
        metadata_changed || child_changed
    }
}

/// Element backing [`TruncatingText`].
///
/// A transparent layout wrapper around a `Tooltip<TextView>` child: it forwards
/// constraints to the child, measures the full string's intrinsic single-line
/// width, and arms the child tooltip only while that width overflows the
/// available width. Hover/follow-cursor/overlay emission all flow through the
/// standard child path — the overlay collector recurses into `children()`, and
/// the passive-hover tracker resolves the child `TooltipElement` directly.
pub struct TruncatingTextElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    full: String,
    font_size: Option<f32>,
    font_family: Option<String>,
    /// Last measured truncation state — the value pushed to the child tooltip's
    /// `armed` flag.
    truncated: bool,
    /// Captured at mount; used to schedule a frame when the gate flips at layout
    /// so the overlay layer reconciles on the next pass.
    scheduler: Option<Arc<SchedulerBinding>>,
    dirty: DirtyFlags,
}

impl TruncatingTextElement {
    /// Typed mutable access to the wrapped `TooltipElement`.
    fn child_tooltip_mut(&mut self) -> Option<&mut TooltipElement> {
        self.child.as_element_mut().as_any_mut().downcast_mut()
    }

    /// Typed mutable access to the wrapped `TooltipElement`, panicking if the
    /// child is not a `TooltipElement`. The child is always built from
    /// `Tooltip<TextView>` so this never fails in practice.
    fn child_tooltip_expect(&mut self) -> &mut TooltipElement {
        self.child_tooltip_mut()
            .expect("TruncatingTextElement child is always a TooltipElement")
    }

    /// Resolve the `TextStyle` used to measure the full string's intrinsic
    /// width. Mirrors what the display `TextView` resolves: single-line, with
    /// the same explicit font size / family the builder set. Environment
    /// fallbacks (font size, family) are applied from the layout `ctx`.
    fn measure_style(&self, ctx: &LayoutCtx) -> crate::style::TextStyle {
        let mut style = crate::style::TextStyle::default().single_line();
        if let Some(size) = self.font_size {
            style.font_size = size;
        } else if let Some(env_size) = ctx.get::<crate::environment::EnvFontSize>() {
            style.font_size = env_size.0;
        }
        if let Some(family) = &self.font_family {
            style.font_family = Some(family.clone());
        } else if let Some(env_family) = ctx.get::<crate::environment::EnvFontFamily>() {
            style.font_family = Some(env_family.0.clone());
        }
        if style.font_family.is_none()
            && let Some(default) = ctx.get::<crate::text::DefaultFontFamily>()
        {
            style.font_family = Some(default.name().to_string());
        }
        style
    }

    /// Measure whether the full string overflows `available_width` on a single
    /// line. Uses the same `TextMeasurer` `TextElement` uses, measured
    /// UNCONSTRAINED so the result is the intrinsic single-line width.
    fn measure_truncated(&self, available_width: f32, ctx: &LayoutCtx) -> bool {
        if self.full.is_empty() || !available_width.is_finite() {
            return false;
        }
        let Some(measurer) = ctx.get::<crate::text::TextMeasurer>() else {
            // No measurer (estimate fallback): cannot reliably decide
            // truncation, so never arm — a fitting label must not spuriously
            // show a tooltip.
            return false;
        };
        let style = self.measure_style(ctx);
        let intrinsic = measurer.measure(&self.full, &style, None).width;
        intrinsic > available_width + TRUNCATION_EPSILON
    }

    /// Push the freshly-measured truncation state onto the child tooltip's gate.
    /// When the flip is observable (it changed the tooltip's `should_show()` —
    /// see [`TooltipElement::set_armed`]'s return contract), schedule a frame so
    /// the overlay layer reconciles on the next pass. Unobservable flips — the
    /// routine probe round trip on cells nobody hovers — schedule nothing.
    ///
    /// Deliberately schedules a frame but does NOT mark this element dirty in the
    /// dirty registry. A registry mark expects a later rebuild pass to clear
    /// it — but this element may live as a `VirtualGrid`
    /// (`kui::composites::VirtualGrid`) cell, which is built at layout time and
    /// is NOT reconciled in place on a normal rebuild. A mark on such a cell is
    /// never cleared, so `has_dirty()` would stay true forever and a host's
    /// `pump_until_idle`-style loop would never converge. The bare
    /// `request_frame(Lane::Rebuild)` wakes the host without that unclearable
    /// mark, and `TooltipElement::set_armed` independently raises the provider
    /// registry's tree-clean sync bit, so this layout-time gate is also correct
    /// when no input entrypoint preceded it.
    fn apply_gate(&mut self, truncated: bool) {
        self.truncated = truncated;
        let changed = self
            .child_tooltip_mut()
            .map(|t| t.set_armed(truncated))
            .unwrap_or(false);
        if changed && let Some(scheduler) = &self.scheduler {
            scheduler.request_frame(crate::frame::Lane::Rebuild);
        }
    }
}

impl Element for TruncatingTextElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward constraints to the child, adopt its size,
        // record the child's full-bleed LOCAL bounds.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(size);
        self.child_bounds = Rect::new(crate::layout::Point::ZERO, own);

        // Gate the tooltip on truncation against the bounded max-width
        // constraint. An UNBOUNDED-width layout is a natural-size measurement
        // probe (e.g. a flex stack measures a `.fill_width()` child loose to
        // learn its intrinsic size before re-proposing a tight width) — it
        // carries no information about the real available width, so it must NOT
        // touch the gate. Re-gating on every unbounded probe would flip the
        // armed flag on/off twice per frame inside a flex parent (loose measure
        // disarms, tight fill re-arms), each flip waking another frame — an
        // infinite relayout loop. So only a bounded-width layout, which reflects
        // the actual available width, updates the gate; the unbounded probe
        // preserves the last bounded result.
        //
        // BOUNDED probes still exist and cannot be filtered by value: a stack
        // laid under an Unconstrained main axis re-lays a `.fill_width()`
        // child at `AtMost(its own just-measured intrinsic width)` (remaining
        // is zero), at which the text always "fits" — so inside nested fill
        // stacks every full relayout runs a disarm→rearm round trip through
        // this gate. That round trip is harmless ONLY because
        // [`TooltipElement::set_armed`] is non-destructive: it never touches
        // the tracker-mirrored hover state or the in-flight dwell (see the
        // "shows one frame then never again" regression tests).
        if constraints.has_bounded_width() {
            let truncated = self.measure_truncated(constraints.max.width, ctx);
            self.apply_gate(truncated);
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render_culled(ctx, size);
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn first_baseline(&self) -> Option<f32> {
        self.child.first_baseline()
    }

    fn last_baseline(&self) -> Option<f32> {
        self.child.last_baseline()
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

impl Lifecycle for TruncatingTextElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.scheduler = Some(Arc::clone(ctx.scheduler()));
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.scheduler = None;
    }
}

#[cfg(test)]
mod tests;
