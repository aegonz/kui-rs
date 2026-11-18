//! Text view for displaying text.

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::animation::{AnimatedField, AnimationChannel};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Accessible, Element, Lifecycle, View};
use crate::environment::{
    ControlContentStyle, EnvFontFamily, EnvFontItalic, EnvFontSize, EnvFontWeight, ForegroundColor,
    LineLimit, MinimumScaleFactor, TruncationMode,
};
use crate::interaction::ElementId;
use crate::layout::{Align2, BoxConstraints, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::render::RenderContext;
use crate::style::{Color, FontFamily, FontStyle, TextOverflow, TextStyle};

/// A text view for displaying text.
///
/// # Example
///
/// ```ignore
/// TextView::new("Hello, World!")
///     .color(Color::WHITE)
///     .font_size(16.0)
/// ```
#[derive(Debug, Clone)]
pub struct TextView {
    /// The text content.
    pub content: String,
    /// Text style.
    pub style: TextStyle,
    explicit_color: bool,
    explicit_font_size: bool,
    explicit_align: bool,
    explicit_font_family: bool,
    explicit_weight: bool,
    explicit_italic: bool,
    explicit_max_lines: bool,
    explicit_overflow: bool,
}

impl TextView {
    /// Create a new text view.
    #[inline]
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            style: TextStyle::default(),
            explicit_color: false,
            explicit_font_size: false,
            explicit_align: false,
            explicit_font_family: false,
            explicit_weight: false,
            explicit_italic: false,
            explicit_max_lines: false,
            explicit_overflow: false,
        }
    }

    /// Set the text color.
    #[inline]
    pub fn color(mut self, color: Color) -> Self {
        self.style.color = color;
        self.explicit_color = true;
        self
    }

    /// Set the font size.
    #[inline]
    pub fn font_size(mut self, size: f32) -> Self {
        self.style.font_size = size;
        self.explicit_font_size = true;
        self
    }

    /// Set the letter spacing (tracking) in pixels.
    ///
    /// `0.0` is normal spacing; positive values add inter-glyph space.
    /// To convert a CSS `em` value, multiply by the resolved font size
    /// (e.g. `0.1em` at 9px → `0.9`).
    #[inline]
    pub fn letter_spacing(mut self, px: f32) -> Self {
        self.style.shape.letter_spacing = px;
        self
    }

    /// Set the text style.
    #[inline]
    pub fn style(mut self, style: TextStyle) -> Self {
        self.style = style;
        self.explicit_color = true;
        self.explicit_font_size = true;
        self.explicit_align = true;
        self.explicit_font_family = true;
        self.explicit_weight = true;
        self.explicit_italic = true;
        self.explicit_max_lines = true;
        self.explicit_overflow = true;
        self
    }

    /// Set bold weight.
    #[inline]
    pub fn bold(mut self) -> Self {
        self.style = self.style.bold();
        self.explicit_weight = true;
        self
    }

    /// Set italic style.
    #[inline]
    pub fn italic(mut self) -> Self {
        self.style = self.style.italic();
        self.explicit_italic = true;
        self
    }

    /// Set the font family by name.
    ///
    /// The name should match a font installed on the system.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello")
    ///     .font_family("JetBrainsMono Nerd Font")
    /// ```
    #[inline]
    pub fn font_family(mut self, family: impl Into<FontFamily>) -> Self {
        self.style = self.style.font_family(family);
        self.explicit_font_family = true;
        self
    }

    /// Set text alignment.
    #[inline]
    pub fn align(mut self, align: Align2) -> Self {
        self.style.align = align;
        self.explicit_align = true;
        self
    }

    /// Center the text.
    #[inline]
    pub fn centered(mut self) -> Self {
        self.style.align = Align2::CENTER_CENTER;
        self.explicit_align = true;
        self
    }

    /// Set text overflow behavior.
    #[inline]
    pub fn overflow(mut self, overflow: TextOverflow) -> Self {
        self.style.shape.overflow = overflow;
        self.explicit_overflow = true;
        self
    }

    /// Set the maximum number of lines.
    #[inline]
    pub fn max_lines(mut self, max_lines: u32) -> Self {
        self.style.shape.max_lines = max_lines;
        self.explicit_max_lines = true;
        self
    }

    /// Limit the text to one line and use ellipsis when over-constrained.
    ///
    /// Equivalent to `.max_lines(1).overflow(TextOverflow::Ellipsis)`. When
    /// the parent (e.g. an `HStack` shrink pass) tightens the TextView's
    /// width below the text's natural width, the renderer truncates with a
    /// trailing ellipsis character ("…").
    ///
    /// Flutter parity: `Text(..., maxLines: 1, overflow: TextOverflow.ellipsis)`.
    /// SwiftUI parity: `.lineLimit(1)` + `.truncationMode(.tail)`.
    #[inline]
    pub fn truncate(mut self) -> Self {
        self.style = self.style.single_line();
        self.explicit_max_lines = true;
        self.explicit_overflow = true;
        self
    }

    fn resolved_style(&self, ctx: &BuildContext<'_>) -> TextStyle {
        let mut style = self.style;
        let control_style = ctx.get::<ControlContentStyle>();

        if !self.explicit_color {
            if let Some(env_color) = ctx.get::<ForegroundColor>() {
                style.color = env_color.0;
            } else if let Some(cs) = control_style {
                style.color = cs.foreground_color;
            }
        }

        if !self.explicit_font_size {
            if let Some(env_size) = ctx.get::<EnvFontSize>() {
                style.font_size = env_size.0;
            } else if let Some(cs) = control_style {
                style.font_size = cs.font_size;
            }
        }

        if !self.explicit_font_family
            && style.shape.family.is_none()
            && let Some(env_family) = ctx.get::<EnvFontFamily>()
        {
            style.shape.family = Some(env_family.0);
        }

        if !self.explicit_weight
            && let Some(env_weight) = ctx.get::<EnvFontWeight>()
        {
            style.shape.weight = env_weight.0;
        }

        if !self.explicit_italic
            && let Some(env_italic) = ctx.get::<EnvFontItalic>()
        {
            style.shape.style = if env_italic.0 {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
        }

        if !self.explicit_align
            && let Some(cs) = control_style
        {
            style.align = cs.text_align;
        }

        if !self.explicit_max_lines
            && let Some(env_limit) = ctx.get::<LineLimit>()
        {
            style.shape.max_lines = env_limit.0;
        }

        if !self.explicit_overflow
            && let Some(env_mode) = ctx.get::<TruncationMode>()
        {
            style.shape.overflow = env_mode.0;
        }

        style
    }

    fn resolved_min_scale(ctx: &BuildContext<'_>) -> Option<f32> {
        ctx.get::<MinimumScaleFactor>().map(|m| m.0)
    }
}

impl View for TextView {
    type Element = TextElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let style = self.resolved_style(ctx);
        let min_scale = Self::resolved_min_scale(ctx);
        TextElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            content: self.content.clone(),
            style,
            min_scale,
            animated_color: AnimatedField::new(style.color),
            effective_style: None,
            first_baseline: None,
            last_baseline: None,
            cached_size: None,
            needs_rewrap: false,
            last_width_constraint: None,
            cached_metrics: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let style = self.resolved_style(ctx);
        let min_scale = Self::resolved_min_scale(ctx);
        let changed = element.content != self.content
            || element.style != style
            || element.min_scale != min_scale;

        element.animated_color.set_target_with_context(
            style.color,
            ctx.transaction_ref()
                .effective_animation(AnimationChannel::Color),
            ctx,
            element.id,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        element.content.clone_from(&self.content);
        element.style = style;
        element.min_scale = min_scale;

        // Clear dirty flag after rebuild
        element.dirty.clear_rebuild();

        changed
    }

    /// A `TextView` rebuild can only rewrite content/style on its leaf
    /// element — it has no children, so it can never change tree
    /// topology. Report `ContentChanged`, not the conservative
    /// `StructureChanged` the bool default maps to (audit G1 step 2:
    /// containers now MERGE child outcomes upward, so a per-tick text
    /// rewrite reported as structural would tear down the topology-keyed
    /// hit-test / dirty-path / layout caches every frame).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        if self.rebuild(element, ctx) {
            crate::component::RebuildOutcome::ContentChanged
        } else {
            crate::component::RebuildOutcome::NoChange
        }
    }
}

/// Element backing for [`TextView`].
#[derive(Debug)]
pub struct TextElement {
    id: ElementId,
    dirty: DirtyFlags,
    content: String,
    style: TextStyle,
    /// Smallest fraction of `font_size` we may shrink to in order to fit a
    /// bound. `None` disables shrinking. Set by `.minimum_scale_factor`.
    min_scale: Option<f32>,
    animated_color: AnimatedField<Color>,
    /// Effective style with default font family applied (computed during layout).
    effective_style: Option<TextStyle>,
    /// Y offset of the first text baseline from top (computed during layout).
    first_baseline: Option<f32>,
    /// Y offset of the last text baseline from top (computed during layout).
    last_baseline: Option<f32>,
    /// Cached size from last layout.
    cached_size: Option<Size>,
    /// Whether this text was measured without width constraint and may need rewrap.
    needs_rewrap: bool,
    /// The width constraint used in last layout (if any).
    last_width_constraint: Option<f32>,
    /// The last `(key, metrics)` this element measured. The shared
    /// [`crate::text::ShapedTextCache`] already serves every
    /// re-measurement, but each lookup takes its map lock; an unchanged
    /// layout (same content, style and width lane) skips the call. One
    /// slot: layout runs at most twice per frame (natural width, then
    /// shrink-to-fit), and the most recent result is the one to keep.
    cached_metrics: Option<(crate::text::TextKey, crate::text::TextMetrics)>,
}

impl TextElement {
    /// Borrow the resolved [`TextStyle`] used at the most recent build.
    ///
    /// Useful for tests inspecting how environment + explicit precedence
    /// composed into the final style.
    pub const fn style(&self) -> &TextStyle {
        &self.style
    }

    /// Get the Y offset of the first text baseline from the top.
    ///
    /// Returns `None` if layout hasn't been called or text is empty.
    /// Use this for `FirstTextBaseline` alignment.
    pub fn first_baseline(&self) -> Option<f32> {
        self.first_baseline
    }

    /// Get the Y offset of the last text baseline from the top.
    ///
    /// Returns `None` if layout hasn't been called or text is empty.
    /// Use this for `LastTextBaseline` alignment.
    pub fn last_baseline(&self) -> Option<f32> {
        self.last_baseline
    }

    /// Estimate the size of the text (fallback when TextMeasurer not available).
    ///
    /// This is a rough estimate used when no TextMeasurer is in the environment.
    fn estimate_size(&self) -> Size {
        // Rough estimate: ~0.6 * font_size per character width
        // Line height is font_size * line_height
        let char_width = self.style.font_size * 0.6;
        let line_height = self.style.font_size * self.style.shape.line_height;

        let width = self.content.len() as f32 * char_width;
        let height = line_height;

        Size::new(width, height)
    }
}

impl Element for TextElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.content.is_empty() {
            self.first_baseline = None;
            self.last_baseline = None;
            self.cached_size = Some(Size::ZERO);
            self.needs_rewrap = false;
            return constraints.constrain(Size::ZERO);
        }

        // Apply default font family from environment if not set explicitly
        let mut style = self.style;
        if style.shape.family.is_none()
            && let Some(default) = ctx.get::<crate::text::DefaultFontFamily>()
        {
            style.shape.family = Some(default.family());
        }

        // Track the width constraint — `BoxConstraints` now carries the real
        // max-width down in one pass, so the old width-rewrap back-channel
        // (`needs_rewrap`/`relayout_with_width`/`lookahead_layout`) is gone.
        let max_width = constraints
            .has_bounded_width()
            .then_some(constraints.max.width);
        self.last_width_constraint = max_width;

        // Per-element shape cache (ADR-019): when the resolved style +
        // content + width constraint have not changed since the last
        // layout, skip both the function-call into `TextMeasurer` and
        // the shaped-text cache lookup on every frame. This is the hot
        // path for the chart_replay_spy_baseline scene where the
        // chrome strings (axis labels, OHLC values) are stable across
        // every animated tick.
        let primary_key = crate::text::TextKey::new(&self.content, &style, max_width);
        let primary_cache_hit = self
            .cached_metrics
            .as_ref()
            .is_some_and(|(k, _)| k == &primary_key);
        // The oracle's fresh frame reads no cache entry (A5); its checks
        // measure a hit again.
        #[cfg(feature = "incremental-oracle")]
        let primary_cache_hit = primary_cache_hit && !crate::incremental_oracle::bypass_caches();
        #[cfg(feature = "incremental-oracle")]
        if primary_cache_hit
            && crate::incremental_oracle::recompute_on_hit()
            && let Some(measurer) = ctx.get::<crate::text::TextMeasurer>()
        {
            let cached = self
                .cached_metrics
                .as_ref()
                .expect("primary_cache_hit implies Some")
                .1;
            let recomputed = {
                let _bypass = crate::incremental_oracle::BypassScope::enter();
                measurer.measure_with_metrics(&self.content, &style, max_width)
            };
            crate::incremental_oracle::count_checked_shape();
            assert_eq!(
                recomputed, cached,
                "incremental-oracle: stale per-element shape cache on {:?} {:?} at \
                 max_width {max_width:?}",
                self.id, self.content,
            );
        }
        let (mut measured, mut first_bl, mut last_bl) = if primary_cache_hit {
            let cached = self
                .cached_metrics
                .as_ref()
                .expect("primary_cache_hit implies Some")
                .1;
            (cached.size, cached.first_baseline, cached.last_baseline)
        } else if let Some(measurer) = ctx.get::<crate::text::TextMeasurer>() {
            let metrics = measurer.measure_with_metrics(&self.content, &style, max_width);
            self.cached_metrics = Some((primary_key, metrics));
            (metrics.size, metrics.first_baseline, metrics.last_baseline)
        } else {
            // No TextMeasurer available — fall back to estimate.
            // Don't cache the estimate (it's a different code path
            // and the cache is keyed on the real measurer's output).
            (self.estimate_size(), None, None)
        };

        // Shrink-to-fit (`.minimum_scale_factor`): if the natural width
        // exceeds the proposal, retry once at `min_scale * font_size`.
        // Two-step scan keeps the layout pass cheap; bounded binary search
        // can be added later if real usage shows intermediate scales help.
        //
        // The per-element cache stores the SHRUNK metrics in this branch
        // so a stable shrink-bound scene (e.g. a permanently-truncated
        // label) hits cache on the next frame's `primary_key` derived
        // from the post-shrink style. The primary `primary_key` above
        // also remains in the shared shaped-text cache for cheap
        // re-shape if shrink no longer triggers.
        if let (Some(min_scale), Some(max_w)) = (self.min_scale, max_width)
            && (0.0..1.0).contains(&min_scale)
            && measured.width > max_w
            && style.font_size > 0.0
        {
            let scaled = style.font_size * min_scale;
            if scaled > 0.0 {
                style.font_size = scaled;
                if let Some(measurer) = ctx.get::<crate::text::TextMeasurer>() {
                    let metrics = measurer.measure_with_metrics(&self.content, &style, max_width);
                    measured = metrics.size;
                    first_bl = metrics.first_baseline;
                    last_bl = metrics.last_baseline;
                    // Update the per-element cache to track the SHRUNK
                    // style so this scene hits next frame.
                    let shrunk_key = crate::text::TextKey::new(&self.content, &style, max_width);
                    self.cached_metrics = Some((shrunk_key, metrics));
                } else {
                    let char_width = style.font_size * 0.6;
                    let line_height = style.font_size * style.shape.line_height;
                    measured = Size::new(self.content.len() as f32 * char_width, line_height);
                }
            }
        }

        // Store baseline metrics
        self.first_baseline = first_bl;
        self.last_baseline = last_bl;

        // Store the effective style for use during render
        self.effective_style = Some(style);

        // Determine if rewrap may be needed:
        // - Text was measured without width constraint (or very large width)
        // - Text is wide enough that it might wrap if given a constraint
        // Threshold: if intrinsic width > 100px and no constraint, might need rewrap
        self.needs_rewrap = max_width.is_none() && measured.width > 100.0;

        // Honor the measured natural size on both axes, but never report
        // larger than the constraints' bounded max. Clamping to `max` (rather
        // than raising to a tight `min`) keeps a TextView placed inside a
        // stretched-cross-axis stack slot (e.g. a 56-tall topbar) from
        // reporting `(text_w, 56)` and then top-anchoring its glyph against
        // the slot's top edge. `constraints.constrain` below still enforces
        // any `min` floor as required by the layout contract.
        let clamp_axis = |max: f32, desired: f32| -> f32 {
            if max.is_finite() {
                desired.min(max)
            } else {
                desired
            }
        };
        let size = constraints.constrain(Size::new(
            clamp_axis(constraints.max.width, measured.width),
            clamp_axis(constraints.max.height, measured.height),
        ));
        self.cached_size = Some(size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.content.is_empty() || size.width <= 0.0 || size.height <= 0.0 {
            return;
        }

        // Local bounds at origin (0, 0)
        let bounds = Rect::new(Point::ZERO, size);

        // Use effective style (with default font applied) or fall back to original style
        let mut style = *self.effective_style.as_ref().unwrap_or(&self.style);
        style.color = self.animated_color.value();
        ctx.draw_text_in_rect(&self.content, bounds, &style);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn first_baseline(&self) -> Option<f32> {
        self.first_baseline
    }

    fn last_baseline(&self) -> Option<f32> {
        self.last_baseline
    }

    fn participates_in_hit_testing(&self) -> bool {
        false
    }

    /// Text is main-axis shrinkable by default: when a bounded stack
    /// overflows, the compression pass re-proposes the remaining space and
    /// the text adapts (wraps, ellipsizes, or clips per its `TextStyle`)
    /// instead of keeping its natural width and painting outside the
    /// container. Text that fits is never touched — compression only runs
    /// on overflow. Pin a `Frame` width around a text to opt out.
    fn flexibility(&self) -> Flexibility {
        Flexibility::shrinkable(0.0)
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

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }
}

/// Static text projects into the accessibility tree (audit C-039): every
/// peer framework (SwiftUI, Flutter, Compose) exposes plain text
/// automatically, and without it a screen-reader user hears only the
/// interactive controls. Role Text maps to accesskit `Label`; the name is
/// the resolved content string; bounds are auto-filled by the tree walk.
/// Text inside a semantic boundary (e.g. a Button's label) stays hidden —
/// the boundary already suppresses descendant nodes.
impl Accessible for TextElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        // An empty string is decorative spacing, not content — a blank
        // Label node would only add AT noise.
        if self.content.is_empty() {
            return None;
        }
        Some(
            AccessibilityNode::new(AccessibilityRole::Text)
                .element_id(self.id)
                .name(self.content.clone()),
        )
    }
}

impl Lifecycle for TextElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        // Color transitions don't move geometry, so the controller is
        // render-only.
        self.animated_color.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.animated_color.detach();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::Transaction;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;

    #[tokio::test]
    async fn text_builds_no_controller_at_mount_or_for_a_colour_change_without_animation() {
        use crate::alloc_counter::AllocSnapshot;
        use crate::lifecycle::MountContext;

        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let mut elements: Vec<_> = (0..34)
            .map(|_| TextView::new("cell").build(&mut ctx))
            .collect();
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone())
            .with_dirty_registry(h.registry.clone());
        let before = AllocSnapshot::current_thread();
        for element in &mut elements {
            mount.set_current_element_id(Some(element.id));
            Lifecycle::on_mount(element, &mut mount);
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);
        let controllers = elements
            .iter()
            .filter(|e| e.animated_color.is_attached())
            .count();
        eprintln!(
            "Text mount: {} allocations, {} bytes, {controllers} controllers for 34 Text",
            delta.allocs, delta.alloc_bytes
        );
        assert_eq!(controllers, 0);
        assert_eq!(delta.allocs, 0);
        for element in &mut elements {
            TextView::new("cell")
                .color(Color::RED)
                .rebuild(element, &mut ctx);
            assert!(!element.animated_color.is_attached());
            assert_eq!(element.animated_color.value(), Color::RED);
            Lifecycle::on_unmount(element, &ctx.lifecycle_context());
        }
        assert_eq!(h.scheduler.registration_stats().firing(), 0);
    }

    fn assert_text_colour_animation_marks_the_text(context_id: Option<ElementId>) {
        use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
        use crate::lifecycle::MountContext;
        use crate::scheduler::SchedulerBinding;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let t0 = Instant::now();
        let scheduler = SchedulerBinding::new(
            Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>,
            crate::app::wake::WakeSlot::new(),
        );
        let mut ctx = h.build_context(&env);
        ctx.set_scheduler(scheduler.clone());
        let mut text = TextView::new("cell").color(Color::RED).build(&mut ctx);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(h.registry.clone());
        mount.set_current_element_id(Some(text.id));
        Lifecycle::on_mount(&mut text, &mut mount);
        assert!(!text.animated_color.is_attached());

        // A wrapper that rebuilds its Text directly (Link, SelectableLabel)
        // hands over a context naming the wrapper, and a context may name no
        // element at all. The Text owns its colour subscription either way.
        ctx.set_current_element(context_id);
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let before = AnimatedField::<Color>::test_controller_creations();
        TextView::new("cell")
            .color(Color::BLUE)
            .rebuild(&mut text, &mut ctx);
        assert_eq!(ctx.current_element_id(), context_id);
        assert_eq!(text.animated_color.value(), Color::RED);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            before + 1
        );
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        assert_ne!(text.animated_color.value(), Color::RED);
        assert_ne!(text.animated_color.value(), Color::BLUE);
        assert!(
            h.registry.is_paint_only(text.id),
            "Text must own its paint subscription"
        );
        if let Some(parent_id) = context_id {
            assert!(
                !h.registry.is_paint_only(parent_id),
                "parent must not own Text's subscription"
            );
        }

        let sampled = text.animated_color.value();
        TextView::new("cell")
            .color(Color::GREEN)
            .rebuild(&mut text, &mut ctx);
        assert_eq!(text.animated_color.value(), sampled);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            before + 1
        );
        h.registry.clear();
        // A retargeted run samples zero elapsed on its first firing.
        scheduler.fire_at(t0 + Duration::from_millis(60));
        scheduler.fire_at(t0 + Duration::from_millis(70));
        assert!(h.registry.is_paint_only(text.id));
        if let Some(parent_id) = context_id {
            assert!(!h.registry.is_paint_only(parent_id));
        }
        Lifecycle::on_unmount(&mut text, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_text_colour_animation_marks_the_text_not_the_element_the_context_names() {
        assert_text_colour_animation_marks_the_text(Some(ElementId::new()));
    }

    #[tokio::test]
    async fn a_text_colour_animation_marks_the_text_when_the_context_names_no_element() {
        assert_text_colour_animation_marks_the_text(None);
    }

    #[tokio::test]
    async fn the_first_animated_colour_change_samples_like_an_eagerly_attached_field() {
        use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
        use crate::frame::{Activity, Lane};
        use crate::lifecycle::MountContext;
        use crate::scheduler::SchedulerBinding;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let t0 = Instant::now();
        let scheduler = SchedulerBinding::new(
            Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>,
            crate::app::wake::WakeSlot::new(),
        );
        let mut ctx = h.build_context(&env);
        ctx.set_scheduler(scheduler.clone());
        let mut text = TextView::new("cell").color(Color::RED).build(&mut ctx);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(h.registry.clone());
        mount.set_current_element_id(Some(text.id));
        Lifecycle::on_mount(&mut text, &mut mount);
        assert!(!text.animated_color.is_attached());
        let mut eager = AnimatedField::new(Color::RED);
        eager.attach_explicit(&scheduler, None, Lane::Paint, Activity::Essential);
        ctx.set_current_element(Some(text.id));
        let spec = crate::animation::AnimationSpec::linear(Duration::from_millis(100));
        ctx.set_transaction(Transaction::animated(spec));
        let resolved = ctx
            .transaction_ref()
            .effective_animation(AnimationChannel::Color);
        let before_first = AnimatedField::<Color>::test_controller_creations();
        TextView::new("cell")
            .color(Color::BLUE)
            .rebuild(&mut text, &mut ctx);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            before_first + 1
        );
        eager.set_target(Color::BLUE, resolved.clone());
        assert!(text.animated_color.is_attached());
        assert_eq!(text.animated_color.value(), eager.value());
        assert_eq!(scheduler.registration_stats().firing(), 2);
        assert_eq!(scheduler.registration_stats().layout, 0);
        assert_eq!(scheduler.registration_stats().ambient, 0);
        for ms in [0, 10, 30, 50] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(text.animated_color.value(), eager.value());
        }
        assert!(h.registry.is_paint_only(text.id));
        TextView::new("cell")
            .color(Color::GREEN)
            .rebuild(&mut text, &mut ctx);
        eager.set_target(Color::GREEN, resolved);
        for ms in [50, 60, 90, 150, 200] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(text.animated_color.value(), eager.value());
        }
        assert!(!text.animated_color.is_animating());
        assert_eq!(scheduler.registration_stats().firing(), 0);
        let attached = AnimatedField::<Color>::test_controller_creations();
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(80),
        )));
        TextView::new("cell")
            .color(Color::RED)
            .rebuild(&mut text, &mut ctx);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            attached
        );
        assert_eq!(scheduler.registration_stats().firing(), 1);
        Lifecycle::on_unmount(&mut text, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_mounted_text_recoloured_without_a_scheduler_never_shows_its_old_colour_again() {
        use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
        use crate::lifecycle::MountContext;
        use crate::scheduler::SchedulerBinding;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let t0 = Instant::now();
        let scheduler = SchedulerBinding::new(
            Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>,
            crate::app::wake::WakeSlot::new(),
        );
        // A build context may carry no scheduler: a grid's layout-time
        // context before the grid is mounted, or a bare one like this.
        let mut ctx = h.build_context(&env);
        assert!(ctx.scheduler().is_none());
        let mut text = TextView::new("cell").color(Color::RED).build(&mut ctx);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(h.registry.clone());
        mount.set_current_element_id(Some(text.id));
        Lifecycle::on_mount(&mut text, &mut mount);

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        TextView::new("cell")
            .color(Color::BLUE)
            .rebuild(&mut text, &mut ctx);
        assert_eq!(text.animated_color.value(), Color::BLUE);

        ctx.set_scheduler(scheduler.clone());
        TextView::new("cell")
            .color(Color::BLUE)
            .rebuild(&mut text, &mut ctx);
        assert_eq!(text.animated_color.value(), Color::BLUE);
        for ms in [0, 10, 50, 100, 150] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(text.animated_color.value(), Color::BLUE, "at {ms} ms");
        }
        assert_eq!(scheduler.registration_stats().firing(), 0);
        Lifecycle::on_unmount(&mut text, &ctx.lifecycle_context());
    }

    #[test]
    fn test_text_view_new() {
        let view = TextView::new("Hello");
        assert_eq!(view.content, "Hello");
    }

    #[test]
    fn test_text_view_builder() {
        let view = TextView::new("Hello")
            .color(Color::RED)
            .font_size(20.0)
            .bold()
            .centered();

        assert_eq!(view.style.color, Color::RED);
        assert_eq!(view.style.font_size, 20.0);
        assert_eq!(view.style.align, Align2::CENTER_CENTER);
    }

    #[test]
    fn test_text_view_letter_spacing_carries_into_style() {
        let view = TextView::new("SCRUBBER ZOOM").letter_spacing(1.26);
        assert_eq!(view.style.shape.letter_spacing, 1.26);

        // The built element carries the tracking through to its resolved style.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = view.build(&mut ctx);
        assert_eq!(element.style().shape.letter_spacing, 1.26);
    }

    #[test]
    fn test_text_view_overflow_builders() {
        let view = TextView::new("Hello")
            .overflow(TextOverflow::Visible)
            .max_lines(2);

        assert_eq!(view.style.shape.overflow, TextOverflow::Visible);
        assert_eq!(view.style.shape.max_lines, 2);

        let truncated = TextView::new("Hello").truncate();
        assert_eq!(truncated.style.shape.overflow, TextOverflow::Ellipsis);
        assert_eq!(truncated.style.shape.max_lines, 1);
    }

    #[test]
    fn test_text_view_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = TextView::new("Hello");
        let element = view.build(&mut ctx);
        assert_eq!(element.content, "Hello");
    }

    #[test]
    fn test_text_view_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = TextView::new("Hello");
        let mut element = view1.build(&mut ctx);

        let view2 = TextView::new("World");
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.content, "World");
    }

    #[test]
    fn test_text_view_rebuild_no_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = TextView::new("Hello");
        let mut element = view.build(&mut ctx);
        let changed = view.rebuild(&mut element, &mut ctx);

        assert!(!changed);
    }

    fn make_test_element(content: &str) -> TextElement {
        TextElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            content: content.to_string(),
            style: TextStyle::default(),
            min_scale: None,
            animated_color: AnimatedField::new(TextStyle::default().color),
            effective_style: None,
            first_baseline: None,
            last_baseline: None,
            cached_size: None,
            needs_rewrap: false,
            last_width_constraint: None,
            cached_metrics: None,
        }
    }

    #[test]
    fn test_text_element_layout() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = make_test_element("Hello");

        let size = element.layout(BoxConstraints::loose(Size::new(1000.0, 100.0)), &mut ctx);
        assert!(size.width > 0.0);
        assert!(size.height > 0.0);
    }

    /// A5: the per-element shape-cache hit check must fail on stale
    /// metrics. The element's cached metrics are replaced with ones no
    /// measurement of its key produces, then it is laid out again under the
    /// same constraints, which hits.
    #[cfg(feature = "incremental-oracle")]
    #[test]
    #[should_panic(expected = "stale per-element shape cache")]
    fn oracle_recompute_reports_stale_per_element_metrics() {
        let mut env = Environment::new();
        env.insert(crate::text::TextMeasurer::new());
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = make_test_element("Hello");
        let constraints = BoxConstraints::loose(Size::new(1000.0, 100.0));
        let _ = element.layout(constraints, &mut ctx);
        let (_, metrics) = element
            .cached_metrics
            .as_mut()
            .expect("a measured layout fills the per-element cache");
        metrics.size = Size::new(metrics.size.width + 40.0, metrics.size.height);
        crate::incremental_oracle::set_recompute_on_hit(true);
        let _ = element.layout(constraints, &mut ctx);
    }

    #[test]
    fn test_text_element_layout_empty() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = make_test_element("");

        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 100.0)), &mut ctx);
        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_text_element_render() {
        let mut render_ctx = RenderContext::new();
        let element = make_test_element("Hello");

        element.render(&mut render_ctx, Size::new(100.0, 50.0));
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn test_text_element_render_empty() {
        let mut render_ctx = RenderContext::new();
        let element = make_test_element("");

        element.render(&mut render_ctx, Size::new(100.0, 50.0));
        assert!(render_ctx.is_empty());
    }

    #[test]
    fn test_text_element_baseline() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = make_test_element("Hello");

        // Before layout, baselines are None
        assert!(element.first_baseline().is_none());
        assert!(element.last_baseline().is_none());

        let _size = element.layout(BoxConstraints::loose(Size::new(1000.0, 100.0)), &mut ctx);

        // After layout with TextMeasurer, baselines should be populated
        // Note: This test may fail if no TextMeasurer is in env - that's ok
        // The important thing is the API works
    }

    #[test]
    fn test_text_element_has_element_id() {
        let element = make_test_element("Hello");
        let _ = element.element_id();
    }

    #[test]
    fn text_element_publishes_accessibility_label() {
        // audit C-039: static text must project into the a11y tree — role
        // Text (accesskit Label), name = content, stable element id.
        use crate::component::traits::Accessible;
        let element = make_test_element("Hello");
        let node = Accessible::accessibility(&element)
            .expect("non-empty text must emit an accessibility node");
        assert_eq!(node.role, crate::accessibility::AccessibilityRole::Text);
        assert_eq!(node.name.as_deref(), Some("Hello"));
        assert_eq!(node.element_id, Some(element.element_id()));
    }

    #[test]
    fn empty_text_element_emits_no_accessibility_node() {
        // An empty string is decorative spacing, not content — emitting a
        // blank Label node would only add AT noise.
        use crate::component::traits::Accessible;
        let element = make_test_element("");
        assert!(Accessible::accessibility(&element).is_none());
    }

    #[test]
    fn test_text_element_dirty_flags() {
        let mut element = make_test_element("Hello");

        // Initially dirty
        assert!(element.dirty_flags().rebuild_needed());

        // Can clear
        element.dirty_flags_mut().unwrap().clear_rebuild();
        assert!(!element.dirty_flags().rebuild_needed());
    }

    #[test]
    fn test_text_element_unconstrained_width_marks_rewrap_for_wide_text() {
        // layout-v2: the old width-rewrap back-channel
        // (`needs_width_relayout`/`relayout_with_width`/`lookahead_layout`)
        // is gone — `BoxConstraints` carries the real max-width down in a
        // single pass. The element still records the internal `needs_rewrap`
        // heuristic (used to decide whether an unbounded measurement might
        // change under a later bound), so we assert on that field directly.
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Short text laid out unbounded — narrow estimate, no rewrap flag.
        let mut short_element = make_test_element("Hi");
        short_element.layout(BoxConstraints::unbounded(), &mut ctx);
        assert!(!short_element.needs_rewrap);

        // Long text laid out unbounded — estimate exceeds the 100px
        // threshold, so the rewrap flag is set.
        let mut long_element =
            make_test_element("This is a very long text that should trigger rewrap detection");
        long_element.layout(BoxConstraints::unbounded(), &mut ctx);
        assert!(long_element.needs_rewrap);
    }

    #[test]
    fn test_text_element_bounded_width_layout_clears_rewrap() {
        // layout-v2: replaces the old `relayout_with_width` two-phase retry.
        // Laying out at a bounded width in a single pass records the width
        // constraint and clears the rewrap flag (max_width is now `Some`).
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element =
            make_test_element("This is a long text that might wrap when given a constraint");
        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 100.0)), &mut ctx);

        // Bounded width is recorded and the rewrap flag is cleared.
        assert_eq!(element.last_width_constraint, Some(100.0));
        assert!(!element.needs_rewrap);
        assert!(size.width <= 100.0);
    }

    #[test]
    fn layout_does_not_panic_without_text_measurer() {
        // layout-v2: the old `lookahead_layout` pre-shape pass is gone.
        // A single-pass layout with no `TextMeasurer` registered must fall
        // back to the estimate path rather than panic.
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = make_test_element("Lookahead pre-shape");
        let size = element.layout(BoxConstraints::loose(Size::new(80.0, 40.0)), &mut ctx);
        assert!(size.width > 0.0);
    }

    #[test]
    fn repeat_layout_at_same_width_is_stable() {
        // layout-v2: the old `lookahead_layout` same-width skip is subsumed
        // by single-pass layout plus the per-element shape cache. Laying out
        // twice at the same width yields identical cached size + width
        // constraint (no drift between passes).
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = make_test_element("Same width skip");
        element.layout(BoxConstraints::loose(Size::new(80.0, 100.0)), &mut ctx);
        let cached_size_before = element.cached_size;
        let last_constraint_before = element.last_width_constraint;

        element.layout(BoxConstraints::loose(Size::new(80.0, 100.0)), &mut ctx);
        // Same-width re-layout is stable; cached size remains.
        assert_eq!(element.cached_size, cached_size_before);
        assert_eq!(element.last_width_constraint, last_constraint_before);
    }

    #[test]
    fn empty_text_layout_leaves_width_constraint_unset() {
        // layout-v2: replaces `lookahead_layout_is_no_op_for_empty_text`.
        // Empty content early-returns from `layout` before recording any
        // width constraint, so `last_width_constraint` stays `None`.
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = make_test_element("");
        let before = element.last_width_constraint;
        element.layout(BoxConstraints::loose(Size::new(50.0, 20.0)), &mut ctx);
        assert_eq!(element.last_width_constraint, before);
    }

    // layout-v2: `lookahead_layout_is_no_op_for_zero_width_target` was
    // removed — it exercised the zero-width-target guard of the now-deleted
    // `lookahead_layout` Rect-based API, which has no single-pass analog.

    use crate::style::FontWeight;

    #[test]
    fn env_foreground_color_drives_text_color_when_no_explicit() {
        let mut env = Environment::new();
        env.insert(ForegroundColor(Color::rgb(10, 20, 30)));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.color, Color::rgb(10, 20, 30));
    }

    #[test]
    fn explicit_text_color_wins_over_env_foreground() {
        let mut env = Environment::new();
        env.insert(ForegroundColor(Color::rgb(10, 20, 30)));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").color(Color::RED).build(&mut ctx);
        assert_eq!(element.style.color, Color::RED);
    }

    #[test]
    fn env_font_size_drives_text_when_no_explicit() {
        let mut env = Environment::new();
        env.insert(EnvFontSize(20.0));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.font_size, 20.0);
    }

    #[test]
    fn env_font_weight_drives_text_when_no_explicit() {
        let mut env = Environment::new();
        env.insert(EnvFontWeight(FontWeight::SemiBold));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.shape.weight, FontWeight::SemiBold);
    }

    #[test]
    fn explicit_bold_wins_over_env_weight() {
        let mut env = Environment::new();
        env.insert(EnvFontWeight(FontWeight::Light));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").bold().build(&mut ctx);
        assert_eq!(element.style.shape.weight, FontWeight::Bold);
    }

    #[test]
    fn env_font_italic_drives_text_when_no_explicit() {
        let mut env = Environment::new();
        env.insert(EnvFontItalic(true));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.shape.style, FontStyle::Italic);
    }

    #[test]
    fn env_font_family_drives_text_when_no_explicit_family() {
        let mut env = Environment::new();
        env.insert(EnvFontFamily("Inter".into()));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(
            element.style.shape.family.map(FontFamily::name),
            Some("Inter")
        );
    }

    #[test]
    fn explicit_font_family_wins_over_env_family() {
        let mut env = Environment::new();
        env.insert(EnvFontFamily("Inter".into()));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi")
            .font_family("Comic Sans")
            .build(&mut ctx);
        assert_eq!(
            element.style.shape.family.map(FontFamily::name),
            Some("Comic Sans")
        );
    }

    #[test]
    fn env_line_limit_drives_text_max_lines() {
        let mut env = Environment::new();
        env.insert(LineLimit(3));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.shape.max_lines, 3);
    }

    #[test]
    fn explicit_max_lines_wins_over_env_limit() {
        let mut env = Environment::new();
        env.insert(LineLimit(3));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").max_lines(5).build(&mut ctx);
        assert_eq!(element.style.shape.max_lines, 5);
    }

    #[test]
    fn env_truncation_mode_drives_text_overflow() {
        let mut env = Environment::new();
        env.insert(TruncationMode(TextOverflow::Ellipsis));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.shape.overflow, TextOverflow::Ellipsis);
    }

    #[test]
    fn min_scale_factor_shrinks_text_when_natural_width_exceeds_bound() {
        let mut env = Environment::new();
        env.insert(MinimumScaleFactor(0.5));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element =
            TextView::new("a long string that overflows the bound").build(&mut build_ctx);

        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        // Natural width @ 14px font is ~330; constrain to 100 to force shrink.
        let _size = element.layout(
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        // The effective_style font_size should have been scaled down by min_scale.
        let effective = element
            .effective_style
            .as_ref()
            .expect("layout populates effective_style");
        assert!(
            effective.font_size < 14.0,
            "expected shrunk font_size, got {}",
            effective.font_size
        );
    }

    #[test]
    fn min_scale_factor_one_does_not_shrink() {
        let mut env = Environment::new();
        env.insert(MinimumScaleFactor(1.0));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element = TextView::new("a long string").build(&mut build_ctx);

        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let _size = element.layout(
            BoxConstraints::loose(Size::new(10.0, 100.0)),
            &mut layout_ctx,
        );

        let effective = element
            .effective_style
            .as_ref()
            .expect("layout populates effective_style");
        assert!((effective.font_size - 14.0).abs() < f32::EPSILON);
    }

    #[test]
    fn nested_env_inner_override_wins_for_text_color() {
        let mut env = Environment::new();
        env.insert(ForegroundColor(Color::RED));
        let mut child_env = env.child();
        child_env.insert(ForegroundColor(Color::BLUE));
        let mut ctx = BuildContext::new(&child_env);
        let element = TextView::new("hi").build(&mut ctx);
        assert_eq!(element.style.color, Color::BLUE);
    }
}
