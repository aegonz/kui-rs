//! Progress and spinner composites.
//!
//! - [`ProgressBar`]: horizontal track with a filled portion. `value(Some(t))`
//!   gives a determinate bar (`t` clamped to `[0, 1]`); `value(None)` becomes
//!   indeterminate — a small segment sweeps left-to-right on a frame-paced
//!   loop.
//! - [`Spinner`]: small rotating arc indicator. Always indeterminate.
//!
//! Both expose [`AccessibilityRole::ProgressBar`] (Spinner uses the same role
//! to match SwiftUI's `ProgressView` and AccessKit's `ProgressIndicator`).
//! Per-role payload (`value`, `min`, `max`, `indeterminate`) lands as part of
//! Phase 4's `AccessibilityRole` extension; today the value is exposed via
//! [`AccessibilityNode::value`] as a percentage string for screen readers.
//!
//! # AnimationSpec
//!
//! Indeterminate bars and spinners install a continuous render-only
//! [`Ticker`] on the per-window [`SchedulerBinding`]. The ticker has no
//! end — it stays registered as long as the element is mounted in
//! indeterminate mode and is dropped on unmount. Determinate progress
//! and idle (mounted but Spinner-less) elements register nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::component::ElementNode;
use crate::component::{
    Accessible, BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Flexibility, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::render::RenderContext;
use crate::scheduler::{Ticker, TickerProvider};
use crate::style::{Color, Stroke};

// ---------------------------------------------------------------------------
// ProgressBar
// ---------------------------------------------------------------------------

/// Visual style for [`ProgressBar`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressBarStyle {
    /// Track height in logical pixels. Width comes from the proposal.
    pub height: f32,
    /// Corner radius of the track and fill.
    pub corner_radius: f32,
    /// Background of the empty portion of the bar.
    pub track_color: Color,
    /// Color of the filled portion (determinate) or the moving segment
    /// (indeterminate).
    pub fill_color: Color,
    /// Period in seconds for one indeterminate sweep across the bar.
    pub indeterminate_period_secs: f32,
    /// Width of the moving segment, expressed as a fraction of the bar width.
    /// Clamped to `[0.05, 1.0]` at render time.
    pub indeterminate_segment_fraction: f32,
}

impl Default for ProgressBarStyle {
    fn default() -> Self {
        Self {
            height: 6.0,
            corner_radius: 3.0,
            track_color: Color::rgb(0x2a, 0x2a, 0x3a),
            fill_color: Color::rgb(0x89, 0xb4, 0xfa),
            indeterminate_period_secs: 1.5,
            indeterminate_segment_fraction: 0.3,
        }
    }
}

/// Progress indicator bar bound to an optional value in `[0, 1]`.
///
/// `None` makes it indeterminate. See module docs for animation details.
#[derive(Debug, Clone)]
pub struct ProgressBar {
    value: Option<f32>,
    style: ProgressBarStyle,
    accessibility_label: Option<String>,
}

impl ProgressBar {
    /// Determinate progress at `value` (clamped to `[0, 1]`).
    #[must_use]
    pub fn determinate(value: f32) -> Self {
        Self {
            value: Some(clamp01(value)),
            style: ProgressBarStyle::default(),
            accessibility_label: None,
        }
    }

    /// Indeterminate progress (animated sweep).
    #[must_use]
    pub fn indeterminate() -> Self {
        Self {
            value: None,
            style: ProgressBarStyle::default(),
            accessibility_label: None,
        }
    }

    /// Apply a custom style.
    #[must_use]
    pub fn style(mut self, style: ProgressBarStyle) -> Self {
        self.style = style;
        self
    }

    /// Set an accessibility label exposed alongside the percentage value.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Returns the current value, if determinate.
    #[must_use]
    pub fn value(&self) -> Option<f32> {
        self.value
    }
}

impl View for ProgressBar {
    type Element = ProgressBarElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let active = Arc::new(AtomicBool::new(self.value.is_none()));
        ProgressBarElement {
            id: ElementId::new(),
            value: self.value,
            style: self.style.clone(),
            accessibility_label: self.accessibility_label.clone(),
            animation_active: active,
            animation_ticker: None,
            epoch: ctx.animation_time(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let mode_changed = element.value.is_some() != self.value.is_some();
        let value_changed = element.value != self.value;
        let style_changed = element.style != self.style;
        element.value = self.value;
        element.style = self.style.clone();
        element.accessibility_label = self.accessibility_label.clone();
        // Only the indeterminate variant ticks the binding.
        element
            .animation_active
            .store(self.value.is_none(), Ordering::Relaxed);
        if mode_changed && self.value.is_none() {
            // Reset epoch so a freshly indeterminate bar starts at the bar's
            // left edge instead of mid-sweep.
            element.epoch = ctx.animation_time();
        }
        // Sync the ticker with the active state. The indeterminate bar is
        // a continuous source — flagged so test harnesses can settle while
        // it remains active.
        element.refresh_animation_ticker();
        element.dirty.clear_rebuild();
        value_changed | style_changed | mode_changed
    }
}

/// Element backing [`ProgressBar`].
pub struct ProgressBarElement {
    id: ElementId,
    value: Option<f32>,
    style: ProgressBarStyle,
    accessibility_label: Option<String>,
    animation_active: Arc<AtomicBool>,
    /// Continuous render-only ticker. Built lazily on mount, then started
    /// while `animation_active` is set (indeterminate mode), stopped when
    /// the bar switches to determinate. The callback is a no-op — the
    /// renderer reads `epoch` and `animation_time` directly each frame.
    animation_ticker: Option<Ticker>,
    epoch: Instant,
    dirty: DirtyFlags,
}

impl ProgressBarElement {
    /// Start the ticker while in indeterminate mode; stop it when the bar
    /// switches to determinate. The ticker must already be built (in
    /// `on_mount`); pre-mount activity is picked up by the post-mount
    /// refresh.
    fn refresh_animation_ticker(&mut self) {
        let Some(ticker) = self.animation_ticker.as_mut() else {
            return;
        };
        if self.animation_active.load(Ordering::Relaxed) {
            ticker.start();
        } else {
            ticker.stop();
        }
    }

    /// True when running in indeterminate mode.
    #[inline]
    #[must_use]
    pub fn is_indeterminate(&self) -> bool {
        self.value.is_none()
    }

    /// Current value. `None` for indeterminate bars.
    #[inline]
    #[must_use]
    pub fn value(&self) -> Option<f32> {
        self.value
    }
}

impl Element for ProgressBarElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // ProgressBar fills its proposed width (the bar is decorative — there's
        // no intrinsic preferred width). Falls back to 160 px when the width
        // axis is unbounded (e.g., placed in a free-form ZStack).
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            160.0
        };
        constraints.constrain(Size::new(width, self.style.height))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let bounds = Rect::new(Point::ZERO, size);
        // Track.
        ctx.fill_rounded_rect(bounds, self.style.corner_radius, self.style.track_color);

        if let Some(value) = self.value {
            // Determinate fill.
            let fill_width = size.width * clamp01(value);
            if fill_width > 0.0 {
                let fill = Rect::from_xywh(0.0, 0.0, fill_width, size.height);
                ctx.fill_rounded_rect(fill, self.style.corner_radius, self.style.fill_color);
            }
        } else {
            // Indeterminate sweep. Compute t in [0, 1) from elapsed time.
            let period = self.style.indeterminate_period_secs.max(0.05);
            let elapsed = ctx.animation_time().saturating_duration_since(self.epoch);
            let t = (elapsed.as_secs_f32() / period).rem_euclid(1.0);
            let segment = self.style.indeterminate_segment_fraction.clamp(0.05, 1.0) * size.width;
            // Sweep moves from x = -segment to x = size.width across one period
            // so the segment enters from the left and exits the right.
            let x = -segment + t * (size.width + segment);
            let visible_x = x.max(0.0);
            let visible_right = (x + segment).min(size.width);
            let visible_width = (visible_right - visible_x).max(0.0);
            if visible_width > 0.0 {
                let rect = Rect::from_xywh(visible_x, 0.0, visible_width, size.height);
                ctx.fill_rounded_rect(rect, self.style.corner_radius, self.style.fill_color);
            }
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn flexibility(&self) -> Flexibility {
        Flexibility::Flexible { priority: 0 }
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Accessible for ProgressBarElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::ProgressBar)
            .element_id(self.id)
            .payload(crate::accessibility::RolePayload::ProgressBar {
                value: self.value.map_or(0.0, clamp01),
                indeterminate: self.value.is_none(),
            });
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        if let Some(value) = self.value {
            node = node.value(format!("{}%", (clamp01(value) * 100.0).round() as i32));
        } else {
            node = node.value("indeterminate");
        }
        Some(node)
    }
}

// ---------------------------------------------------------------------------
// Spinner
// ---------------------------------------------------------------------------

/// Visual style for [`Spinner`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpinnerStyle {
    /// Diameter in logical pixels.
    pub diameter: f32,
    /// Stroke width of the spinner arc.
    pub stroke_width: f32,
    /// Track color (the dim full circle the arc rotates over).
    pub track_color: Color,
    /// Foreground color of the rotating arc.
    pub arc_color: Color,
    /// Period in seconds for one full rotation.
    pub period_secs: f32,
    /// Angular extent of the arc in radians (half a circle by default).
    pub arc_radians: f32,
    /// Number of straight-line segments used to approximate the arc. Higher
    /// values smooth the curve at a small render cost.
    pub segment_count: u32,
}

impl Default for SpinnerStyle {
    fn default() -> Self {
        Self {
            diameter: 18.0,
            stroke_width: 2.0,
            track_color: Color::rgba(0x6c, 0x70, 0x86, 0x55),
            arc_color: Color::rgb(0x89, 0xb4, 0xfa),
            period_secs: 1.0,
            arc_radians: std::f32::consts::PI,
            segment_count: 24,
        }
    }
}

/// Always-spinning circular indicator.
#[derive(Debug, Clone)]
pub struct Spinner {
    style: SpinnerStyle,
    accessibility_label: Option<String>,
}

impl Spinner {
    /// Default spinner.
    #[must_use]
    pub fn new() -> Self {
        Self {
            style: SpinnerStyle::default(),
            accessibility_label: None,
        }
    }

    /// Apply a custom style.
    #[must_use]
    pub fn style(mut self, style: SpinnerStyle) -> Self {
        self.style = style;
        self
    }

    /// Set an accessibility label.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

impl View for Spinner {
    type Element = SpinnerElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        SpinnerElement {
            id: ElementId::new(),
            style: self.style.clone(),
            accessibility_label: self.accessibility_label.clone(),
            ticker: None,
            epoch: ctx.animation_time(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let style_changed = element.style != self.style;
        element.style = self.style.clone();
        element.accessibility_label = self.accessibility_label.clone();
        element.dirty.clear_rebuild();
        style_changed
    }
}

/// Element backing [`Spinner`].
pub struct SpinnerElement {
    id: ElementId,
    style: SpinnerStyle,
    accessibility_label: Option<String>,
    /// Frame-paced continuous ticker. Registered with the binding while the
    /// element is mounted; the renderer reads `epoch` to compute the
    /// per-frame sweep angle.
    ticker: Option<Ticker>,
    epoch: Instant,
    dirty: DirtyFlags,
}

impl Element for SpinnerElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(self.style.diameter, self.style.diameter))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let radius = size.width.min(size.height) * 0.5 - self.style.stroke_width * 0.5;
        if radius <= 0.0 {
            return;
        }
        let center = Point::new(size.width * 0.5, size.height * 0.5);
        // Track: full dim circle behind the arc.
        ctx.stroke_circle(
            center,
            radius,
            Stroke::new(self.style.track_color, self.style.stroke_width),
        );

        let period = self.style.period_secs.max(0.05);
        let elapsed = ctx.animation_time().saturating_duration_since(self.epoch);
        let t = (elapsed.as_secs_f32() / period).rem_euclid(1.0);
        let start_angle = t * std::f32::consts::TAU;
        let arc_extent = self.style.arc_radians.clamp(0.05, std::f32::consts::TAU);

        let segments = self.style.segment_count.max(2);
        let mut points = Vec::with_capacity(segments as usize + 1);
        for i in 0..=segments {
            let frac = i as f32 / segments as f32;
            let angle = start_angle + frac * arc_extent;
            points.push(Point::new(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            ));
        }
        ctx.draw_path(
            &points,
            false,
            Some(Stroke::new(self.style.arc_color, self.style.stroke_width)),
        );
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn flexibility(&self) -> Flexibility {
        Flexibility::Fixed
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Accessible for SpinnerElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::ProgressBar)
            .element_id(self.id)
            .value("indeterminate")
            .payload(crate::accessibility::RolePayload::ProgressBar {
                value: 0.0,
                indeterminate: true,
            });
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }
}

#[inline]
fn clamp01(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

impl Lifecycle for ProgressBarElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        if self.animation_ticker.is_none() {
            // Continuous source — an indeterminate bar never settles on
            // its own. Render-only because the sweep changes opacity /
            // position within a fixed bar height.
            let scheduler = Arc::clone(ctx.scheduler());
            let ticker = scheduler
                .new_ticker(Box::new(|_elapsed| {}))
                .render_only()
                .continuous()
                .label("ProgressBar.indeterminate")
                .build();
            self.animation_ticker = Some(ticker);
        }
        self.refresh_animation_ticker();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.animation_ticker = None;
    }
}

impl Lifecycle for SpinnerElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        // The spinner is a continuous render-only animation: register a
        // frame-paced ticker for the element's lifetime. The renderer
        // reads `epoch` each frame to compute the sweep angle, so the
        // ticker callback is a no-op — the registration itself keeps
        // the binding producing frames.
        self.ticker = Some(
            ctx.scheduler()
                .new_passive_ticker()
                .render_only()
                .continuous()
                .label("Spinner")
                .start(),
        );
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        // Dropping the ticker auto-stops it via `Ticker::Drop`.
        self.ticker = None;
    }
}

impl EventHandler for ProgressBarElement {
    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }
}

impl EventHandler for SpinnerElement {
    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests;
